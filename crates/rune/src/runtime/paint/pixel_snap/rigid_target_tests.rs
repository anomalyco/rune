//! Unit and runtime tests for target-locked `RigidGlide` (`rigid_glide_targeted`), late
//! half-pixel retarget convergence, observer-independent user-scroll detection, and one-shot
//! `give_way` final-step `AnchorShift` scoping.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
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
            assert!(
                c2[1] > -0.46875 && (c2[1] - (-0.46875)) <= 0.015625 + 1e-5,
                "monotone release slope must stay <= 1.0 on 1/64 px step: {c2:?}"
            );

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

    // 3. Pinned collapse (`st.pinned() == true`) enables `hold_corr_y` and `target_y_end` so
    //    above-fold cohorts target-lock onto the resting pinned pixel grid and land at Rest.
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
    assert!(py_driven && phold_corr_y && ptarget_y_end, "pinned collapse must target-lock hold_corr_y onto resting offset");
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

#[test]
fn rigid_glide_held_axis_lands_at_rest_while_preserving_direct_scroll() {
    // 1. Direct scroll on the orthogonal axis (X) while a held Y growth track finishes on its
    //    matching pixel phase: Y lands directly at Rest while X glides and schedules easing.
    let id_x = NodeId(107);
    let mut g = Glides::default();
    g.begin_frame(0.0, [800.0, 600.0]);
    let (_, gl0) = g.rigid_glide_with(id_x, [0.0, -2427.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl0, [false, false]);

    g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
    let (c1, gl1) = g.rigid_glide_with(id_x, [0.0, -1592.5], [false, true], [false, false], [false, true], true);
    assert_eq!(gl1, [false, true]);
    assert!((c1[1] - 0.5).abs() < 1e-4);

    g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
    let (c2, gl2) = g.rigid_glide_with(id_x, [0.0, -1380.25], [false, true], [false, false], [false, true], true);
    assert_eq!(gl2, [false, true]);
    assert!((c2[1] - 0.5).abs() < 1e-4);

    g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
    let (c3, gl3) = g.rigid_glide_with(id_x, [12.35, -1167.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl3, [true, false], "direct scroll on X must glide while held Y lands at Rest");
    assert_eq!(c3, [0.0, 0.0]);
    assert!(g.easing(), "off-grid direct scroll on X must still schedule easing");

    g.begin_frame(4.0 / 60.0, [800.0, 600.0]);
    let (_, gl4) = g.rigid_glide_with(id_x, [12.35, -1167.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl4, [true, false], "X enters Settling while Y remains at Rest");
    assert!(g.easing());

    g.begin_frame(4.0 / 60.0 + super::RIGID_SETTLE + 0.01, [800.0, 600.0]);
    let (_, gl5) = g.rigid_glide_with(id_x, [12.35, -1167.5], [false, false], [false, false], [false, false], true);
    assert_eq!(gl5, [false, false]);
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id_x));

    // 2. Genuine matching-phase user scroll interrupting a held +0.5 px axis (-10.5 -> -9.5 px)
    //    must keep gliding both when driven by moving_hint (glided wheel/momentum) and when driven
    //    by direct_hint (non-notched direct wheel / trackpad input with wake_direct scheduling settle).
    for use_direct_hint in [false, true] {
        let id_user = NodeId(if use_direct_hint { 112 } else { 108 });
        g.begin_frame(1.0, [800.0, 600.0]);
        let _ = g.rigid_glide_scroll(
            id_user,
            [0.0, -10.5],
            [false, false],
            [false, false],
            [false, false],
            [false, false],
            [None, None],
            true,
        );
        g.begin_frame(1.0 + 1.0 / 60.0, [800.0, 600.0]);
        let (ch, glh) = g.rigid_glide_scroll(
            id_user,
            [0.0, -10.5],
            [false, true],
            [false, false],
            [false, false],
            [false, true],
            [None, None],
            true,
        );
        assert_eq!(glh, [false, true]);
        assert!((ch[1] - 0.5).abs() < 1e-4);

        g.begin_frame(1.0 + 2.0 / 60.0, [800.0, 600.0]);
        let (c_scroll, gl_scroll) = g.rigid_glide_scroll(
            id_user,
            [0.0, -9.5],
            [false, !use_direct_hint],
            [false, use_direct_hint],
            [false, false],
            [false, false],
            [None, None],
            true,
        );
        assert_eq!(gl_scroll, [false, true], "matching-phase user scroll after held move must stay gliding (direct={use_direct_hint})");
        assert_eq!(c_scroll[1], 0.0, "1 px user scroll releases held +0.5 px correction");
        if use_direct_hint {
            assert!(g.easing(), "direct user scroll interruption must wake settling");
        }
    }

    // 3. Mismatched (off-phase) held growth completion with no user scroll driver must enter
    //    Settling cleanly from the held correction (+0.5 px) instead of dropping to 0.0 px.
    let id_mismatch = NodeId(113);
    g.begin_frame(1.5, [800.0, 600.0]);
    let _ = g.rigid_glide_with(id_mismatch, [0.0, -2427.5], [false, false], [false, false], [false, false], true);
    g.begin_frame(1.5 + 1.0 / 60.0, [800.0, 600.0]);
    let _ = g.rigid_glide_with(id_mismatch, [0.0, -1592.5], [false, true], [false, false], [false, true], true);
    g.begin_frame(1.5 + 2.0 / 60.0, [800.0, 600.0]);
    let _ = g.rigid_glide_with(id_mismatch, [0.0, -1380.25], [false, true], [false, false], [false, true], true);
    g.begin_frame(1.5 + 3.0 / 60.0, [800.0, 600.0]);
    let (cm, glm) = g.rigid_glide_with(id_mismatch, [0.0, -1167.25], [false, false], [false, false], [false, false], true);
    assert_eq!(glm, [false, true], "off-phase held completion must enter Settling");
    assert!((cm[1] - 0.5).abs() < 1e-4, "off-phase held completion must settle from held +0.5 px, not drop to 0.0: {cm:?}");
    assert!(g.easing(), "Settling must schedule follow-up frames");

    g.begin_frame(1.5 + 3.0 / 60.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
    let (cm_mid, glm_mid) = g.rigid_glide_with(id_mismatch, [0.0, -1167.25], [false, false], [false, false], [false, false], true);
    assert_eq!(glm_mid, [false, true]);
    assert!((cm_mid[1] - 0.375).abs() < 0.02, "mid-settle must smoothstep from +0.5 toward +0.25: {cm_mid:?}");
    assert!(g.easing());

    g.begin_frame(1.5 + 3.0 / 60.0 + super::RIGID_SETTLE + 0.01, [800.0, 600.0]);
    let (_, glm_end) = g.rigid_glide_with(id_mismatch, [0.0, -1167.25], [false, false], [false, false], [false, false], true);
    assert_eq!(glm_end, [false, false]);
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id_mismatch));

    // 4. Held move starting and ending on integer pixels (corr == 0.0) also lands directly at Rest.
    let id_zero = NodeId(109);
    g.begin_frame(2.0, [800.0, 600.0]);
    let _ = g.rigid_glide_with(id_zero, [0.0, -2427.0], [false, false], [false, false], [false, false], true);
    g.begin_frame(2.0 + 1.0 / 60.0, [800.0, 600.0]);
    let (cz1, glz1) = g.rigid_glide_with(id_zero, [0.0, -1592.25], [false, true], [false, false], [false, true], true);
    assert_eq!(glz1, [false, true]);
    assert_eq!(cz1[1], 0.0);
    g.begin_frame(2.0 + 2.0 / 60.0, [800.0, 600.0]);
    let (_, glz2) = g.rigid_glide_with(id_zero, [0.0, -1167.0], [false, false], [false, false], [false, false], true);
    assert_eq!(glz2, [false, false], "held integer-phase axis must land at Rest on final step");
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id_zero));

    // 5. Non-held direct scroll crossing an exact integer pixel (rc == corr == 0.0) stays gliding.
    let id_direct = NodeId(110);
    g.begin_frame(3.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id_direct, [0.0, 0.0], [false, false], [false, false], true);
    g.begin_frame(3.0 + 1.0 / 60.0, [800.0, 600.0]);
    let (_, gld1) = g.rigid_glide(id_direct, [0.0, -0.5], [false, false], [false, false], true);
    assert_eq!(gld1, [false, true]);
    g.begin_frame(3.0 + 2.0 / 60.0, [800.0, 600.0]);
    let (_, gld2) = g.rigid_glide(id_direct, [0.0, -1.0], [false, false], [false, false], true);
    assert_eq!(gld2, [false, true], "non-held direct scroll must stay gliding across integer pixel");

    // 6. Target-locked held motion whose final step lands with moving_hint -> false and
    //    reflow_only == false (e.g. while another scene transition is active) lands directly at Rest.
    let id_target = NodeId(111);
    g.begin_frame(4.0, [800.0, 600.0]);
    let _ = g.rigid_glide_targeted(id_target, [0.0, -1592.5], [false, false], [false, false], [false, false], [None, None], true);
    g.begin_frame(4.0 + 1.0 / 60.0, [800.0, 600.0]);
    let _ = g.rigid_glide_targeted(id_target, [0.0, -1592.5], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    g.begin_frame(4.0 + 2.0 / 60.0, [800.0, 600.0]);
    let (ct2, glt2) = g.rigid_glide_targeted(id_target, [0.0, -1380.25], [false, true], [false, false], [false, true], [None, Some(-1168.51)], true);
    assert_eq!(glt2, [false, true]);
    assert!((ct2[1] - (-0.49)).abs() < 1e-3);
    g.begin_frame(4.0 + 3.0 / 60.0, [800.0, 600.0]);
    let (_, glt3) = g.rigid_glide_targeted(id_target, [0.0, -1168.51], [false, false], [false, false], [false, false], [None, None], true);
    assert_eq!(glt3, [false, false], "target-locked held final step must land at Rest even when reflow_only is false");
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id_target));
}

#[test]
fn matching_phase_direct_wheel_during_held_collapse_stays_gliding() {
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
            el().key("before").w_full().h(502.0),
            fold,
            el().key("after").w_full().h(40.0),
        ]);
        col().key("scroll").size(300.0, 320.0).scroll(ScrollSpec::stick_bottom()).child(stack)
    }

    let mut rt = Runtime::new(State { open: true }, view, (300.0, 320.0), Env::new(true, 1.25));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt.pointer_move(150.0, 160.0);
    rt.frame(1.0 / 60.0);

    // Trigger a pinned fold collapse so scroll_id enters held RigidPhase::Moving (+0.50 px phase).
    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);

    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    assert!(rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id), "pinned collapse must activate held RigidGlide");

    // Interrupt with a non-notched direct wheel scroll of 160.0 pt (exact 200.0 px @ 1.25x,
    // preserving the sub-pixel phase) while unpinning the viewport: direct_hint keeps it gliding.
    rt.wheel(150.0, 160.0, 160.0);
    rt.frame(1.0 / 60.0);
    let st = rt.core().scroll.scrolls.get(&scroll_id).unwrap();
    assert!(!st.pinned(), "upward wheel delta must unpin stick_bottom");
    assert!(st.user_hand_moving(), "direct wheel must mark user_hand_moving on that frame");
    let (y_driven, reflow_only_y, hold_corr_y, _) = rt.core().debug_scroll_rigid_motion_y(scroll_idx, st);
    assert!(!y_driven && !reflow_only_y && !hold_corr_y, "direct wheel clears hold_corr_y without setting y_driven");
    assert!(
        rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id),
        "matching-phase direct wheel interrupting held collapse must keep RigidGlide active"
    );
}

#[test]
fn bottom_clamped_shutting_fold_hold_skips_anchor_shift_and_target_locks_settle() {
    #[derive(Clone, Copy)]
    struct State {
        open: bool,
        before_h: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(
                row()
                    .key("hdr")
                    .w_full()
                    .h(28.0)
                    .fill(Color::WHITE)
                    .sticky_top(0.0)
                    .child(text("Header").color(Color::BLACK)),
            );
        if s.open {
            fold = fold.child(el().key("body").w_full().h(600.0));
        }
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(fold)
            .child(el().key("after").w_full().h(800.0));
        let content = col()
            .w_full()
            .child(el().key("before").w_full().h(s.before_h))
            .child(stack);
        col()
            .key("scroll")
            .size(300.0, 320.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(content)
    }

    for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
        let mut rt = Runtime::new(
            State { open: true, before_h: 500.0 },
            view,
            (300.0, 320.0),
            Env::new(true, scale),
        );
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
        rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
        rt.frame(0.0);
        // 160 pt into the fold (integer px at every scale) so `hide_above` cuts 160 pt and
        // `scroll_by_cut` lands on 500.0 with zero phase residual; `after = 800` keeps `give = None`.
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 660.0));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }

        let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
        let scroll_id = rt.tree.nodes[scroll_idx].id;
        assert!(!rt.core().scroll.scrolls[&scroll_id].pinned());
        assert_eq!(rt.core().scroll.scrolls[&scroll_id].snap_phase.current_phase(), 0.0);

        // Close the fold while placing `fold.top` -11.0 pt above `Hold.inset` so `fold.bottom`
        // clamps the held header over the last 11.0 pt of collapse without `give_way`.
        rt.update(|s, tx| {
            s.open = false;
            s.before_h = 489.0;
            tx.keep_on_screen("hdr");
            tx.animated();
        });

        let fold_id = rt.tree.nodes.iter().find(|n| n.named("fold")).unwrap().id;
        let mut saw_clamped_move = false;
        let mut saw_target_lock = false;
        let mut settled = false;
        for f in 0..90 {
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
            if f == 0 {
                let g = rt.core().motion.grows.get(&fold_id).unwrap();
                assert!(g.give.is_none(), "scale={scale}: test must exercise non-give_way path");
                assert!(g.shut(), "scale={scale}: fold must be shutting");
            }
            let st = rt.core().scroll.scrolls.get(&scroll_id).unwrap();
            assert_eq!(
                st.snap_phase.current_phase(),
                0.0,
                "scale={scale} frame={f}: bottom-clamped shutting fold hold must not inject SnapPhase"
            );
            if st.offset < 500.0 - 0.1 {
                saw_clamped_move = true;
            }
            let (_, _, hold_corr_y, target_y_end) = rt.core().debug_scroll_rigid_motion_y(scroll_idx, st);
            if hold_corr_y && target_y_end {
                saw_target_lock = true;
            }
            if !rt.animating && f > 5 {
                settled = true;
                break;
            }
        }
        assert!(settled, "scale={scale}: fold collapse settled");
        assert!(saw_clamped_move, "scale={scale}: bottom-clamped collapse must shift offset down to 489");
        assert!(saw_target_lock, "scale={scale}: bottom-clamped collapse must target-lock RigidGlide");
        let final_offset = rt.core().scroll.scrolls[&scroll_id].offset;
        assert!((final_offset - 489.0).abs() < 0.05, "scale={scale}: landed at {final_offset}");
        assert!(
            !rt.core().paint.pixel_snap.or_init().easing(),
            "scale={scale}: target-locked bottom-clamped settle must not schedule RIGID_SETTLE easing"
        );
    }
}

#[test]
fn bottom_clamped_fold_lifted_interior_and_following_glyphs_stay_bit_exact() {

    #[derive(Clone, Copy)]
    struct State {
        open: bool,
        before_h: f32,
    }
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let hdr = row()
            .key("hdr")
            .w_full()
            .h(28.0)
            .center_y()
            .fill(Color::WHITE)
            .sticky_top(0.0)
            .child(text("Header").color(Color::BLACK));
        let steps = col().key("steps").w_full().children([
            el().w_full().h(424.0),
            row()
                .key("lifted-last")
                .w_full()
                .h(28.0)
                .center_y()
                .fill(BLUE)
                .child(text("Lifted line").color(GREEN)),
            el().w_full().h(148.0),
        ]);
        let body = col()
            .key("steps-box")
            .w_full()
            .h(if s.open { 600.0 } else { 0.0 })
            .child(steps);
        let fold = col()
            .key("fold")
            .w_full()
            .fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(hdr)
            .child(body);
        let after = col().key("after").w_full().h(800.0).child(
            row()
                .key("after-row")
                .w_full()
                .h(28.0)
                .center_y()
                .fill(RED)
                .child(text("Following row").color(RED)),
        );
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(fold)
            .child(after);
        let content = col()
            .w_full()
            .child(el().key("before").w_full().h(s.before_h))
            .child(stack);
        col()
            .key("scroll")
            .size(300.0, 320.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(content)
    }

    let is_red = |f: [f32; 4]| f[0] > 0.99 && f[1] < 0.01 && f[2] < 0.01;
    let is_blue = |f: [f32; 4]| f[2] > 0.99 && f[0] < 0.01 && f[1] < 0.01;
    let is_green = |f: [f32; 4]| f[1] > 0.99 && f[0] < 0.01 && f[2] < 0.01;

    for scale in [1.0_f32, 1.25, 1.5, 1.75, 1.8125, 2.0] {
        for hz in [60.0_f64, 120.0] {
            let dt = 1.0 / hz;
            let mut rt = Runtime::new(
                State { open: true, before_h: 500.0 },
                view,
                (300.0, 320.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
            rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
            rt.frame(0.0);
            rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 660.0));
            for _ in 0..6 {
                rt.frame(dt);
            }

            let scroll_id = rt.tree.nodes.iter().find(|n| n.named("scroll")).unwrap().id;
            let fold_id = rt.tree.nodes.iter().find(|n| n.named("fold")).unwrap().id;

            rt.update(|s, tx| {
                s.open = false;
                s.before_h = 489.0;
                tx.keep_on_screen("hdr");
                tx.animated();
            });

            let max_frames = (hz * 1.5).round() as usize;
            let mut lifted_rect_base: Option<Vec<f32>> = None;
            let mut lifted_glyph_base: Option<Vec<f32>> = None;
            let mut lifted_samples = 0usize;
            let mut after_rect_base: Option<Vec<f32>> = None;
            let mut after_glyph_base: Option<Vec<f32>> = None;
            let mut after_samples = 0usize;
            let mut settle_frame = None;

            for f in 0..max_frames {
                rt.frame(if f == 0 { 0.0 } else { dt });
                if f == 0 {
                    assert!(rt.core().motion.grows[&fold_id].give.is_none());
                }
                let st = &rt.core().scroll.scrolls[&scroll_id];
                assert_eq!(
                    st.snap_phase.current_phase(),
                    0.0,
                    "scale={scale} hz={hz} frame={f}: spurious SnapPhase"
                );
                // Once bottom-clamping has moved past the 1 px RigidGlide alignment release
                // (`offset <= 497.0`), both lifted interior and following rows are mathematically
                // stationary and must stay 0.00 px bit-exact through settle and trailing frames.
                if st.offset <= 497.0 {
                    let lifted_rects: Vec<f32> = rt
                        .instances
                        .iter()
                        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && is_blue(i.fill))
                        .map(|i| i.rect[1])
                        .collect();
                    let lifted_glyphs: Vec<f32> = rt
                        .instances
                        .iter()
                        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && is_green(i.fill))
                        .map(|i| i.rect[1])
                        .collect();
                    if rt.core().motion.grows[&fold_id].moving()
                        && !lifted_rects.is_empty()
                        && !lifted_glyphs.is_empty()
                    {
                        lifted_samples += 1;
                        if let Some(base) = &lifted_rect_base {
                            assert_eq!(lifted_rects.len(), base.len(), "scale={scale} hz={hz} f={f}: lifted rect count");
                            for (a, b) in lifted_rects.iter().zip(base) {
                                assert!((a - b).abs() < 1e-3, "scale={scale} hz={hz} f={f}: lifted rect drifted {b} -> {a}");
                            }
                        } else {
                            lifted_rect_base = Some(lifted_rects);
                        }
                        if let Some(base) = &lifted_glyph_base {
                            assert_eq!(lifted_glyphs.len(), base.len(), "scale={scale} hz={hz} f={f}: lifted glyph count");
                            for (a, b) in lifted_glyphs.iter().zip(base) {
                                assert!((a - b).abs() < 1e-3, "scale={scale} hz={hz} f={f}: lifted glyph drifted {b} -> {a}");
                            }
                        } else {
                            lifted_glyph_base = Some(lifted_glyphs);
                        }
                    }

                    let after_rects: Vec<f32> = rt
                        .instances
                        .iter()
                        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && is_red(i.fill))
                        .map(|i| i.rect[1])
                        .collect();
                    let after_glyphs: Vec<f32> = rt
                        .instances
                        .iter()
                        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && is_red(i.fill))
                        .map(|i| i.rect[1])
                        .collect();
                    assert!(!after_rects.is_empty() && !after_glyphs.is_empty(), "scale={scale} hz={hz} f={f}: missing after instances");
                    after_samples += 1;
                    if let Some(base) = &after_rect_base {
                        assert_eq!(after_rects.len(), base.len(), "scale={scale} hz={hz} f={f}: after rect count");
                        for (a, b) in after_rects.iter().zip(base) {
                            assert!((a - b).abs() < 1e-3, "scale={scale} hz={hz} f={f}: after rect drifted {b} -> {a}");
                        }
                    } else {
                        after_rect_base = Some(after_rects);
                    }
                    if let Some(base) = &after_glyph_base {
                        assert_eq!(after_glyphs.len(), base.len(), "scale={scale} hz={hz} f={f}: after glyph count");
                        for (a, b) in after_glyphs.iter().zip(base) {
                            assert!((a - b).abs() < 1e-3, "scale={scale} hz={hz} f={f}: after glyph drifted {b} -> {a}");
                        }
                    } else {
                        after_glyph_base = Some(after_glyphs);
                    }
                }
                if settle_frame.is_none() && !rt.animating && f > 5 {
                    settle_frame = Some(f);
                    assert!(
                        !rt.core().paint.pixel_snap.or_init().easing(),
                        "scale={scale} hz={hz} f={f}: settle must not schedule RIGID_SETTLE"
                    );
                }
                if let Some(sf) = settle_frame && f >= sf + 30 {
                    break;
                }
            }
            assert!(settle_frame.is_some(), "scale={scale} hz={hz}: collapse did not settle");
            assert!(lifted_samples >= 3, "scale={scale} hz={hz}: expected >= 3 lifted samples, got {lifted_samples}");
            assert!(after_samples >= 30, "scale={scale} hz={hz}: expected >= 30 after samples, got {after_samples}");
        }
    }
}

#[test]
fn targeted_rigid_release_is_monotone_and_lands_at_rest_without_settling_tail() {
    let cases = [
        // Exact sub-1 px opposite-phase span (`10.60 -> 11.40`): old `0.5 * span` reversed backward.
        (10.60_f32, 11.40_f32, 16usize),
        // Reverse direction (`11.40 -> 10.60`).
        (11.40_f32, 10.60_f32, 16usize),
        // Typical bottom-pinned fold spans crossing fractional pixel phases (e.g. 1.98x / 1.8125x).
        (-210.40_f32, -321.28_f32, 24usize),
        (-321.28_f32, -210.40_f32, 24usize),
        (-100.375_f32, -101.625_f32, 20usize),
    ];
    for (idx, &(start, end, steps)) in cases.iter().enumerate() {
        let id = NodeId(900 + idx as u64);
        let mut g = Glides::default();
        let mut t = 0.0_f64;
        g.begin_frame(t, [800.0, 600.0]);
        let (_, gl0) = g.rigid_glide_targeted(id, [0.0, start], [false, false], [false, false], [false, false], [None, None], true);
        assert_eq!(gl0, [false, false]);
        let start_snapped = (start + 0.5).floor();
        let end_snapped = (end + 0.5).floor();

        // Commit frame (`delta = 0`): must hold `round(start)` with 0.000 px jump.
        t += 1.0 / 60.0;
        g.begin_frame(t, [800.0, 600.0]);
        let (c0, gl_c0) = g.rigid_glide_targeted(id, [0.0, start], [false, true], [false, false], [false, true], [None, Some(end)], true);
        assert_eq!(gl_c0, [false, true]);
        let mut prev_eff = start + c0[1];
        assert!((prev_eff - start_snapped).abs() < 1e-4, "case {idx}: dt=0 jumped {start_snapped} -> {prev_eff}");

        let dir = (end - start).signum();
        for s in 1..=steps {
            t += 1.0 / 60.0;
            g.begin_frame(t, [800.0, 600.0]);
            let frac = s as f32 / steps as f32;
            let raw = start + (end - start) * frac;
            let (c, gl) = g.rigid_glide_targeted(id, [0.0, raw], [false, true], [false, false], [false, true], [None, Some(end)], true);
            assert_eq!(gl, [false, true]);
            let eff = raw + c[1];
            let step_signed = (eff - prev_eff) * dir;
            assert!(
                step_signed >= -1e-4,
                "case {idx} step {s}: non-monotone reversal {prev_eff} -> {eff} (dir={dir})"
            );
            prev_eff = eff;
        }
        assert!((prev_eff - end_snapped).abs() < 1e-3, "case {idx}: arrival eff {prev_eff} != {end_snapped}");

        // Settle frame: moving_hint flips false -> lands directly at Rest with zero Settling tail.
        t += 1.0 / 60.0;
        g.begin_frame(t, [800.0, 600.0]);
        let (_, gl_land) = g.rigid_glide_targeted(id, [0.0, end], [false, false], [false, false], [false, false], [None, None], true);
        assert_eq!(gl_land, [false, false], "case {idx}: must land directly at Rest");
        assert!(!g.easing(), "case {idx}: must not schedule RIGID_SETTLE tail");
        assert!(!g.has_active_rigid(id), "case {idx}: rigid track must be idle at Rest");
    }
}

#[test]
fn glides_under_subpixel_rigid_shift_stay_bit_exact_without_double_phase_ease() {
    let rest = [0.0, 517.0, 240.0, 545.0];
    let r0 = [0.0, 35.0, 300.0, 70.0];

    // 1. Explicit active RigidGlide starting directly on an integer-aligned first moving frame
    //    (by_y = 10.0 -> rigid_y = -621.25, eff_y = -621.0 == round(-621.25)): must stay bit-exact
    //    at [35.0, 70.0] with zero +0.25 * (10.0 / 13.75) drift and zero follow residual for children.
    let id = NodeId(950);
    let mut g = Glides::default();
    g.begin_frame(0.0, [300.0, 320.0]);
    let m0 = super::Motion { by: [0.0, 13.75, 0.0, 13.75], rest, k: 1.0 };
    let (out0, _) = g.glide(id, m0, r0, super::RigidSnap::rigid_only([0.0, -625.0]), None);
    assert_eq!(out0, r0);

    for (step, &by_y) in [10.0_f32, 7.25, 4.0, 2.25, 0.5, 0.0].iter().enumerate() {
        g.begin_frame((step as f64 + 1.0) / 60.0, [300.0, 320.0]);
        let rigid_y = -611.25 - by_y;
        let eff_y = rigid_y + 0.25;
        let m = super::Motion { by: [0.0, by_y, 0.0, by_y], rest, k: 1.0 };
        let ctx = super::RigidSnap { rigid_gliding: [false, true], ..super::RigidSnap::with_shift([0.0, rigid_y], [0.0, eff_y]) };
        let (out, parent) = g.glide(id, m, r0, ctx, None);
        assert_eq!(out[1], 35.0, "step={step} by_y={by_y}: top edge drifted from 35.0 to {}", out[1]);
        assert_eq!(out[3], 70.0, "step={step} by_y={by_y}: bottom edge drifted from 70.0 to {}", out[3]);
        assert_eq!([parent.left[1], parent.left[3]], [0.0, 0.0], "step={step}: rigid-owned axis must not leak phase follow");
    }
    // Settle frame after rigid_gliding flips false keeps the exact same landing pixels.
    g.begin_frame(7.0 / 60.0, [300.0, 320.0]);
    let m_end = super::Motion { by: [0.0; 4], rest, k: 1.0 };
    let (out_end, _) = g.glide(id, m_end, r0, super::RigidSnap::rigid_only([0.0, -611.25]), None);
    assert_eq!([out_end[1], out_end[3]], [35.0, 70.0]);

    // 2. Fallback residual detection when callers pass only a fractional shift via RigidSnap::with_shift.
    let id_fb = NodeId(951);
    g.begin_frame(8.0 / 60.0, [300.0, 320.0]);
    let (fb0, _) = g.glide(id_fb, m0, r0, super::RigidSnap::rigid_only([0.0, -625.0]), None);
    assert_eq!(fb0, r0);
    for (step, &by_y) in [10.5_f32, 4.0, 0.0].iter().enumerate() {
        g.begin_frame((step as f64 + 9.0) / 60.0, [300.0, 320.0]);
        let rigid_y = -611.25 - by_y;
        let eff_y = rigid_y + 0.25;
        let m = super::Motion { by: [0.0, by_y, 0.0, by_y], rest, k: 1.0 };
        let (out, _) = g.glide(id_fb, m, r0, super::RigidSnap::with_shift([0.0, rigid_y], [0.0, eff_y]), None);
        assert_eq!(out[1], 35.0, "fallback step={step} by_y={by_y}: top edge drifted to {}", out[1]);
        assert_eq!(out[3], 70.0, "fallback step={step} by_y={by_y}: bottom edge drifted to {}", out[3]);
    }
}

#[test]
fn keep_deadband_scales_with_device_quantum_and_preserves_unit_floor() {
    use crate::runtime::scroll::sticky::keeps::keep_deadband_pt;

    let unit = 1.0_f32 / 64.0;
    for scale in [
        f32::NAN,
        f32::NEG_INFINITY,
        -1.0,
        0.0,
        0.5,
        0.75,
        1.0,
        f32::INFINITY,
    ] {
        assert_eq!(
            keep_deadband_pt(scale).to_bits(),
            unit.to_bits(),
            "scale={scale}"
        );
    }
    let max_db = keep_deadband_pt(f32::MAX);
    assert!(
        max_db.is_finite() && max_db > 0.0,
        "max scale deadband must be finite positive: {max_db}"
    );

    for scale in [
        1.1_f32, 1.25, 1.333, 1.5, 1.667, 1.75, 1.8, 1.8125, 2.0, 3.0,
    ] {
        let db = keep_deadband_pt(scale);
        let q = 64.0 * scale;
        assert!(
            db > 0.5 / q && db < 1.0 / q,
            "scale={scale}: db={db} outside (0.5/q, 1/q)"
        );
        for vp in [0.0_f32, 54.0] {
            let vp_drawn = (vp * q).round() / 64.0 / scale;
            for inset in [0.0_f32, 28.0, 100.0] {
                let base_q = ((vp + inset) * q).round();
                let was = base_q / 64.0 / scale - vp_drawn;
                for step in [-1.0_f32, 1.0] {
                    let next_drawn = (base_q + step) / 64.0 / scale;
                    let delta = (next_drawn - vp_drawn - was).abs();
                    assert!(
                        delta >= db,
                        "scale={scale} vp={vp} inset={inset} step={step}: {delta} < {db}"
                    );
                }
            }
        }
    }
}

#[test]
fn fractional_growth_row_in_animating_scroll_keeps_scaled_height() {
    use crate::Live;

    struct State {
        lead_h: f32,
        open: bool,
        frac: Live<f32>,
    }
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut fold = col().key("fold").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0))
            .child(el().key("hdr").w_full().h(20.0));
        if s.open {
            fold = fold.child(el().key("body").w_full().h(40.0));
        }
        let target = el().key("frac-row").w_full().h(100.0).live_h_frac(&s.frac).fill(RED);
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children([fold, target]);
        let content = col().w_full().child(el().key("lead").w_full().h(s.lead_h)).child(stack);
        col().key("scroll").size(200.0, 400.0).scroll(ScrollSpec::stick_bottom()).child(content)
    }

    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut rt = Runtime::new(
            State { lead_h: 20.0, open: true, frac: Live::new(0.5) },
            view,
            (200.0, 400.0),
            Env::new(true, scale),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.lead_h = 80.0;
            s.open = false;
            tx.animated();
        });
        let mut saw_moving_growth_row = false;
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
            let row_idx = rt.tree.nodes.iter().position(|n| n.named("frac-row")).unwrap();
            let row_id = rt.tree.nodes[row_idx].id;
            if rt.core().paint.row_h_at(row_idx) >= 0.0 && rt.core().scene.rest(row_id).is_some() {
                saw_moving_growth_row = true;
            }
            let rect = rt.instances.iter().find(|i| {
                i.kind() == Some(crate::render::Kind::Rect) && i.fill[0] > 0.99 && i.fill[1] < 0.01 && i.fill[2] < 0.01
            }).unwrap_or_else(|| panic!("scale={scale}: missing frac-row rect instance"));
            let want_h_px = 50.0 * scale;
            assert!(
                (rect.rect[3] - want_h_px).abs() <= 1.0 + 1e-3,
                "scale={scale}: expected painted height ~{want_h_px} px (50 pt), got {} px",
                rect.rect[3]
            );
        }
        assert!(saw_moving_growth_row, "scale={scale}: expected animating growth_row in scroll");
    }
}
