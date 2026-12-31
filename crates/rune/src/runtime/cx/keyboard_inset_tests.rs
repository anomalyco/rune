//! Pure-Rust unit & headless `Runtime` tests for animated `keyboard_inset` tracking along UIKit
//! curves, mid-flight reversals, reduced motion / zero-duration snapping, `KeyboardDismissMode`
//! (`None`, `OnDrag`, `Interactive`) state transitions, and 64-bit `El`/`Node` size invariants.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::edit::TextEdit;
use crate::el::KeyboardDismissMode;
use crate::{
    Cx, El, Env, KeyboardCurve, Runtime, ScrollSpec, TextStyle, TouchPhase, col, el, text_input,
};

use super::{
    InteractiveEndOutcome, KeyboardInsetAnim, KeyboardInsetTracker, sanitize_duration,
    sanitize_inset,
};

fn focus_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).expect("key exists");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    _ = rt.frame(0.0);
}

#[test]
fn size_invariants_preserved_on_64bit() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104,
            "Node must remain <= 104 bytes"
        );
    }
}

#[test]
fn uikit_curve_mapping_and_monotonic_endpoints() {
    assert_eq!(KeyboardCurve::from_uikit_raw(0), KeyboardCurve::EaseInOut);
    assert_eq!(KeyboardCurve::from_uikit_raw(1), KeyboardCurve::EaseIn);
    assert_eq!(KeyboardCurve::from_uikit_raw(2), KeyboardCurve::EaseOut);
    assert_eq!(KeyboardCurve::from_uikit_raw(3), KeyboardCurve::Linear);
    assert_eq!(KeyboardCurve::from_uikit_raw(7), KeyboardCurve::IosKeyboard);
    assert_eq!(KeyboardCurve::from_uikit_raw(99), KeyboardCurve::IosKeyboard);

    for curve in [
        KeyboardCurve::EaseInOut,
        KeyboardCurve::EaseIn,
        KeyboardCurve::EaseOut,
        KeyboardCurve::Linear,
        KeyboardCurve::IosKeyboard,
    ] {
        assert_eq!(curve.eval(-0.5), 0.0);
        assert_eq!(curve.eval(0.0), 0.0);
        assert_eq!(curve.eval(1.0), 1.0);
        assert_eq!(curve.eval(1.5), 1.0);
        assert_eq!(curve.eval(f32::NAN), 1.0);

        let mut prev = 0.0_f32;
        for step in 1..=20 {
            let x = step as f32 / 20.0;
            let y = curve.eval(x);
            assert!(
                y >= prev - 1e-6 && y <= 1.0 + 1e-6,
                "curve {curve:?} must be monotonic at x={x}: prev={prev}, y={y}"
            );
            prev = y;
        }
    }

    // iOS curve 7 accelerates rapidly and decelerates smoothly, sitting ahead of linear at x=0.5.
    let ios_mid = KeyboardCurve::IosKeyboard.eval(0.5);
    assert!(
        ios_mid > 0.6 && ios_mid < 0.99,
        "expected iOS curve-7 midpoint ahead of linear, got {ios_mid}"
    );
    assert!((KeyboardCurve::Linear.eval(0.5) - 0.5).abs() < 1e-5);
}

#[test]
fn tracker_sanitization_and_interactive_state_transitions() {
    assert_eq!(sanitize_inset(-10.0), 0.0);
    assert_eq!(sanitize_inset(f32::NAN), 0.0);
    assert_eq!(sanitize_inset(312.0), 312.0);
    assert_eq!(sanitize_duration(0.0), 0.0);
    assert_eq!(sanitize_duration(-1.0), 0.0);
    assert_eq!(sanitize_duration(f32::INFINITY), 0.0);
    assert_eq!(sanitize_duration(99.0), 5.0);

    let mut tracker = KeyboardInsetTracker::default();
    assert!(!tracker.begin_interactive(400.0, 0.0));
    assert!(tracker.set_immediate(312.0));
    assert!(tracker.begin_interactive(400.0, 0.0));
    assert!(!tracker.is_interactive_engaged());

    // Above keyboard top (852 - 312 = 540): does not engage yet.
    assert!(!tracker.update_interactive(500.0, 0.016, 852.0, 1.0));
    assert!(!tracker.is_interactive_engaged());
    assert_eq!(tracker.current(), 312.0);

    // Cross keyboard top edge: engages and tracks 1:1.
    assert!(tracker.update_interactive(600.0, 0.032, 852.0, 1.0));
    assert!(tracker.is_interactive_engaged());
    assert!((tracker.current() - 252.0).abs() < 1e-3);

    // Cancelled ends by restoring, never dismissing.
    assert_eq!(tracker.end_interactive(true, false), InteractiveEndOutcome::Restored);
    assert!(!tracker.dismiss_requested());
    assert!(tracker.is_animating());
    assert_eq!(tracker.target(), 312.0);
}

#[test]
fn animated_keyboard_inset_progresses_smoothly_along_uikit_curve_without_jumping() {
    struct State {
        seen: Rc<RefCell<Vec<(f32, f32, [f32; 4])>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let kb = cx.keyboard_inset();
        let target = cx.keyboard_inset_target();
        let vis = cx.visible_viewport();
        s.seen.borrow_mut().push((kb, target, vis));
        col().size(393.0, 852.0).child(
            el().key("composer")
                .instant_changes()
                .w(393.0)
                .h(48.0)
                .absolute(0.0, (852.0 - 48.0 - kb).max(0.0)),
        )
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        State { seen: seen.clone() },
        view,
        (393.0, 852.0),
        Env::new(true, 3.0),
    );
    assert!(!rt.frame(0.0));
    assert_eq!(rt.keyboard_inset(), 0.0);
    assert_eq!(rt.keyboard_inset_target(), 0.0);
    assert!(rt.core().keyboard_inset_read());
    seen.borrow_mut().clear();

    // Start 0.25s UIKit curve-7 show to 312 pt.
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::IosKeyboard);
    // Duplicate back-to-back notification (WillChangeFrame + WillShow) is idempotent.
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::IosKeyboard);

    // Frame at dt=0: MUST NOT jump immediately to 312.
    assert!(rt.frame(0.0), "in-flight keyboard animation keeps frame animating");
    assert_eq!(rt.keyboard_inset(), 0.0, "no instant jump on start frame");
    assert_eq!(rt.keyboard_inset_target(), 312.0);

    // Step across 60 Hz frames; verify strictly monotonic progression and smooth composer motion.
    let mut samples = vec![rt.keyboard_inset()];
    for _ in 0..14 {
        let animating = rt.frame(1.0 / 60.0);
        let cur = rt.keyboard_inset();
        assert!(cur >= *samples.last().unwrap(), "monotonic show: {samples:?} -> {cur}");
        samples.push(cur);
        assert!(animating, "should still animate before 0.25s completes");
    }

    // Midpoint (frame 7 ~ 0.117s): strictly intermediate and ahead of linear.
    let mid = samples[7];
    assert!(mid > 160.0 && mid < 312.0, "curve-7 midpoint expected in (160, 312), got {mid}");

    // Final step crosses 0.25s, lands exactly at 312.0, and returns to idle.
    assert!(!rt.frame(0.05), "keyboard animation must stop animating once landed");
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);
    let last_vis = seen.borrow().last().unwrap().2;
    assert_eq!(last_vis, [0.0, 0.0, 393.0, 540.0]);
}

#[test]
fn mid_flight_keyboard_reversal_is_continuous_with_zero_jump() {
    let seen = Rc::new(Cell::new(0.0_f32));
    let mut rt = Runtime::new(
        seen.clone(),
        |s: &Rc<Cell<f32>>, cx: &mut Cx<Rc<Cell<f32>>>| {
            s.set(cx.keyboard_inset());
            el().size(393.0, 852.0)
        },
        (393.0, 852.0),
        Env::default(),
    );
    assert!(!rt.frame(0.0));

    // Begin show 0 -> 312 over 0.25s, advance 0.10s.
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::IosKeyboard);
    assert!(rt.frame(0.10));
    let mid_up = rt.keyboard_inset();
    assert!(mid_up > 100.0 && mid_up < 312.0, "expected mid-flight inset, got {mid_up}");
    assert_eq!(seen.get(), mid_up);

    // Reverse to hide 0.0 mid-flight: must start from `mid_up` without jumping to 312 or 0.
    rt.animate_keyboard_inset(0.0, 0.25, KeyboardCurve::IosKeyboard);
    assert!(rt.frame(0.0));
    assert!((rt.keyboard_inset() - mid_up).abs() < 1e-4, "zero jump on reversal");
    assert_eq!(rt.keyboard_inset_target(), 0.0);

    // Halfway back down.
    assert!(rt.frame(0.125));
    let mid_down = rt.keyboard_inset();
    assert!(
        mid_down > 0.0 && mid_down < mid_up,
        "expected smooth descent from {mid_up}, got {mid_down}"
    );

    // Reverse again mid-hide back toward 312.0.
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.0));
    assert!((rt.keyboard_inset() - mid_down).abs() < 1e-4, "zero jump on second reversal");
    assert!(rt.frame(0.125));
    let expected_half = mid_down + (312.0 - mid_down) * 0.5;
    assert!((rt.keyboard_inset() - expected_half).abs() < 0.05);

    // Finish cleanly.
    assert!(!rt.frame(0.15));
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);
}

#[test]
fn zero_duration_and_reduced_motion_snap_keyboard_inset_immediately() {
    let mut rt = Runtime::new(
        (),
        |_: &(), cx: &mut Cx<()>| {
            _ = cx.keyboard_inset();
            el().size(393.0, 852.0)
        },
        (393.0, 852.0),
        Env::default(),
    );
    assert!(!rt.frame(0.0));

    // Zero duration snaps immediately without animating.
    rt.animate_keyboard_inset(312.0, 0.0, KeyboardCurve::IosKeyboard);
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);
    assert!(!rt.frame(0.0));

    // Reduced motion snaps even when duration > 0.
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.0));
    rt.animate_keyboard_inset(0.0, 0.25, KeyboardCurve::IosKeyboard);
    assert_eq!(rt.keyboard_inset(), 0.0);
    assert_eq!(rt.keyboard_inset_target(), 0.0);
    assert!(!rt.frame(0.0));

    // Turning on reduced motion mid-flight snaps on the next frame.
    rt.set_system_reduced_motion(false);
    assert!(!rt.frame(0.0));
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.05));
    assert!(rt.keyboard_inset() > 0.0 && rt.keyboard_inset() < 312.0);
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.016));
    assert_eq!(rt.keyboard_inset(), 312.0);
}

struct ChatState {
    mode: KeyboardDismissMode,
    draft: TextEdit,
    focused: bool,
    rows: usize,
}

fn chat_view(s: &ChatState, cx: &mut Cx<ChatState>) -> El {
    let kb = cx.keyboard_inset();
    let list_h = (852.0 - 48.0 - kb).max(120.0);
    let mut list = col()
        .key("feed")
        .size(393.0, list_h)
        .scroll(ScrollSpec::default())
        .keyboard_dismiss_mode(s.mode);
    for i in 0..s.rows {
        list = list.child(el().key(format!("row-{i}")).w(393.0).h(60.0));
    }
    let field = text_input(&s.draft, TextStyle::new(14.0, 400.0))
        .key("composer")
        .on_edit(|st: &mut ChatState| &mut st.draft)
        .size(393.0, 48.0)
        .on_focus_change(|st: &mut ChatState, on, _| st.focused = on);
    col().size(393.0, 852.0).child(list).child(field)
}

#[test]
fn on_drag_mode_dismisses_keyboard_and_blurs_focused_field_while_none_keeps_it_open() {
    // Mode::None keeps keyboard open during vertical drag.
    let mut rt_none = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::None,
            draft: TextEdit::new("hello"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt_none.window_focus(true);
    _ = rt_none.frame(0.0);
    focus_key(&mut rt_none, "composer");
    assert!(rt_none.state.focused);
    rt_none.set_keyboard_inset(312.0);
    _ = rt_none.frame(0.0);

    rt_none.touch(1, TouchPhase::Started, 100.0, 300.0, 0.0);
    rt_none.touch(1, TouchPhase::Moved, 100.0, 340.0, 0.016);
    rt_none.touch(1, TouchPhase::Ended, 100.0, 340.0, 0.032);
    _ = rt_none.frame(0.016);
    assert!(!rt_none.keyboard_dismiss_requested());
    assert_eq!(rt_none.keyboard_inset(), 312.0);
    assert!(rt_none.state.focused);

    // Mode::OnDrag dismisses as soon as scroll drag begins (even on a short non-overflowing list).
    for rows in [30_usize, 2] {
        let mut rt = Runtime::new(
            ChatState {
                mode: KeyboardDismissMode::OnDrag,
                draft: TextEdit::new("hello"),
                focused: false,
                rows,
            },
            chat_view,
            (393.0, 852.0),
            Env::default(),
        );
        rt.window_focus(true);
        _ = rt.frame(0.0);
        focus_key(&mut rt, "composer");
        assert!(rt.state.focused);
        rt.set_keyboard_inset(312.0);
        _ = rt.frame(0.0);

        rt.touch(1, TouchPhase::Started, 100.0, 200.0, 0.0);
        rt.touch(1, TouchPhase::Moved, 100.0, 230.0, 0.016);
        assert!(rt.keyboard_dismiss_requested(), "rows={rows}: OnDrag must latch dismiss");
        assert!(rt.take_keyboard_dismiss_request());
        assert!(!rt.take_keyboard_dismiss_request());
        assert_eq!(rt.keyboard_inset_target(), 0.0);

        assert!(rt.frame(0.05), "rows={rows}: dismiss animates smoothly");
        assert!(!rt.state.focused, "rows={rows}: OnDrag blurs focused field");
        assert!(rt.keyboard_inset() > 0.0 && rt.keyboard_inset() < 312.0);

        rt.touch(1, TouchPhase::Ended, 100.0, 230.0, 0.066);
        _ = rt.frame(0.30);
        assert!(!rt.core().host.keyboard_inset_animating());
        assert_eq!(rt.keyboard_inset(), 0.0);
    }
}

#[test]
fn interactive_mode_tracks_finger_across_keyboard_edge_and_dismisses_or_restores() {
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("typing"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    rt.set_keyboard_inset(312.0);
    _ = rt.frame(0.0);

    // 1. Drag downward across keyboard top edge (852 - 312 = 540), release ABOVE midpoint -> restore.
    rt.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 430.0, 0.02);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert_eq!(rt.keyboard_inset(), 312.0);

    rt.touch(1, TouchPhase::Moved, 100.0, 600.0, 0.50);
    assert!(rt.keyboard_interactive_dismiss_active());
    assert!((rt.keyboard_inset() - 252.0).abs() < 1e-2);
    _ = rt.frame(0.016);
    assert!((rt.keyboard_inset() - 252.0).abs() < 1e-2);

    // Slow release at y=600 (inset 252 > 156 midpoint): restores smoothly without dismissing.
    rt.touch(1, TouchPhase::Ended, 100.0, 600.0, 1.00);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!(!rt.keyboard_dismiss_requested());
    assert_eq!(rt.keyboard_inset_target(), 312.0);
    assert!(rt.frame(0.02));
    assert!(rt.keyboard_inset() > 252.0 && rt.keyboard_inset() < 312.0);
    assert!(rt.state.focused, "restored drag must keep field focused");
    _ = rt.frame(0.30);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 312.0);

    // 2. Drag past midpoint (y=740 -> inset 112 <= 156) and release -> dismiss smoothly.
    rt.touch(2, TouchPhase::Started, 100.0, 400.0, 2.0);
    rt.touch(2, TouchPhase::Moved, 100.0, 430.0, 2.02);
    rt.touch(2, TouchPhase::Moved, 100.0, 740.0, 2.50);
    assert!(rt.keyboard_interactive_dismiss_active());
    assert!((rt.keyboard_inset() - 112.0).abs() < 1e-2);

    rt.touch(2, TouchPhase::Ended, 100.0, 740.0, 2.80);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!(rt.take_keyboard_dismiss_request());
    assert_eq!(rt.keyboard_inset_target(), 0.0);
    assert!(rt.frame(0.02));
    assert!(!rt.state.focused, "dismissed drag blurs focused field");
    assert!(rt.keyboard_inset() > 0.0 && rt.keyboard_inset() < 112.0);
    _ = rt.frame(0.30);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 0.0);
}

#[test]
fn interactive_mode_fast_downward_flick_dismisses_and_cancelled_touch_restores() {
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("flick"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    rt.set_keyboard_inset(312.0);
    _ = rt.frame(0.0);

    // Cancelled touch past midpoint restores instead of dismissing.
    rt.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 420.0, 0.02);
    rt.touch(1, TouchPhase::Moved, 100.0, 760.0, 0.08);
    assert!((rt.keyboard_inset() - 92.0).abs() < 1e-2);
    rt.touch(1, TouchPhase::Cancelled, 100.0, 760.0, 0.10);
    assert!(!rt.keyboard_dismiss_requested());
    assert_eq!(rt.keyboard_inset_target(), 312.0);
    _ = rt.frame(0.30);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert!(rt.state.focused);

    // Fast downward flick (> 300 pt/s) released above midpoint (y=600 -> inset 252) still dismisses.
    rt.touch(2, TouchPhase::Started, 100.0, 400.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 100.0, 420.0, 1.01);
    rt.touch(2, TouchPhase::Moved, 100.0, 560.0, 1.05);
    rt.touch(2, TouchPhase::Moved, 100.0, 600.0, 1.08); // 40 pt / 0.03 s ~ 1333 pt/s
    rt.touch(2, TouchPhase::Ended, 100.0, 600.0, 1.09);
    assert!(rt.take_keyboard_dismiss_request());
    assert_eq!(rt.keyboard_inset_target(), 0.0);
    _ = rt.frame(0.30);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 0.0);
    assert!(!rt.state.focused);
}

#[test]
fn web_on_drag_dismiss_blurs_without_synthetic_inset_animation_fighting_visual_viewport() {
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::OnDrag,
            draft: TextEdit::new("hello web"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    assert!(rt.state.focused);
    assert!(rt.core_mut().sync_keyboard_inset(312.0));
    _ = rt.frame(0.0);

    // Web `OnDrag` dismissal (`animate_inset = false`) latches the host dismiss request and blurs
    // the focused field without starting a synthetic 250 ms animation that would fight live
    // `visualViewport` samples.
    rt.core_mut()
        .trigger_keyboard_dismiss_on_drag_with_anim(false);
    assert!(rt.keyboard_dismiss_requested());
    assert!(rt.take_keyboard_dismiss_request());
    assert!(!rt.take_keyboard_dismiss_request());
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);

    assert!(
        rt.frame(0.05),
        "web OnDrag dismiss still commits a frame to blur and sync DOM input"
    );
    assert!(
        !rt.state.focused,
        "web OnDrag dismiss blurs the focused field"
    );
    assert_eq!(
        rt.keyboard_inset(),
        312.0,
        "inset stays on live visualViewport value until DOM blur retracts it"
    );

    // Subsequent live `visualViewport` samples drive the inset down smoothly without snapping back.
    assert!(!rt.core_mut().sync_keyboard_inset(312.0));
    assert!(rt.core_mut().sync_keyboard_inset(180.0));
    assert_eq!(rt.keyboard_inset(), 180.0);
    assert!(rt.core_mut().sync_keyboard_inset(0.0));
    assert_eq!(rt.keyboard_inset(), 0.0);
}

#[test]
fn touch_during_closing_keyboard_animation_never_resurrects_phantom_inset() {
    let mut tracker = KeyboardInsetTracker::default();
    assert!(tracker.set_immediate(320.0));
    assert!(tracker.animate_to(0.0, 0.25, KeyboardCurve::Linear, false));
    let (changed, landed) = tracker.step(0.125, false);
    assert!(changed && !landed);
    assert!((tracker.current() - 160.0).abs() < 1e-3);
    assert_eq!(tracker.target(), 0.0);

    // An already-closing keyboard (target == 0) must never arm or resurrect a phantom inset.
    assert!(!tracker.begin_interactive(400.0, 0.0));
    assert!(!tracker.has_interactive());
    assert!(!tracker.update_interactive(740.0, 0.016, 852.0, 1.0));
    assert_eq!(tracker.end_interactive(true, false), InteractiveEndOutcome::None);
    assert_eq!(tracker.target(), 0.0);
    assert!((tracker.current() - 160.0).abs() < 1e-3);

    // `set_immediate` clears both an active animation and an armed drag even when both exist.
    assert!(tracker.animate_to(320.0, 0.25, KeyboardCurve::Linear, false));
    assert!(tracker.begin_interactive(400.0, 0.0));
    assert!(tracker.is_animating() && tracker.has_interactive());
    assert!(tracker.set_immediate(tracker.current()));
    assert!(!tracker.is_animating() && !tracker.has_interactive());

    // Cancelling an engaged drag or active animation reports `true` even when current == target.
    assert!(tracker.set_immediate(320.0));
    assert!(tracker.begin_interactive(400.0, 0.0));
    assert!(tracker.update_interactive(600.0, 0.016, 852.0, 1.0));
    assert!(tracker.update_interactive(500.0, 0.032, 852.0, 1.0));
    assert!(tracker.is_interactive_engaged());
    assert_eq!((tracker.current(), tracker.target()), (320.0, 320.0));
    assert!(tracker.set_immediate(320.0));
    assert!(!tracker.has_interactive());
    assert!(!tracker.set_immediate(320.0));

    // Unengaged armed drag is cleared silently when current and target are unchanged.
    assert!(tracker.begin_interactive(400.0, 0.5));
    assert!(!tracker.is_interactive_engaged());
    assert!(!tracker.set_immediate(320.0));
    assert!(!tracker.has_interactive());

    // `animate_to` immediate-snap branch also reports `true` when ending an engaged drag or anim.
    assert!(tracker.begin_interactive(400.0, 1.0));
    assert!(tracker.update_interactive(600.0, 1.016, 852.0, 1.0));
    assert!(tracker.update_interactive(500.0, 1.032, 852.0, 1.0));
    assert!(tracker.is_interactive_engaged());
    assert!(tracker.animate_to(320.0, 0.0, KeyboardCurve::Linear, false));
    assert!(!tracker.has_interactive());
    assert!(!tracker.animate_to(320.0, 0.0, KeyboardCurve::Linear, false));

    let same_anim = KeyboardInsetAnim {
        from: 320.0,
        to: 320.0,
        elapsed: 0.0,
        duration: 0.25,
        curve: KeyboardCurve::Linear,
    };
    tracker.anim = Some(same_anim);
    assert!(tracker.set_immediate(320.0));
    assert!(!tracker.is_animating());
    tracker.anim = Some(same_anim);
    assert!(tracker.animate_to(320.0, 0.0, KeyboardCurve::Linear, false));
    assert!(!tracker.is_animating());

    // End-to-end: cancelling a touch on an interactive scroll view mid-close keeps closing to 0.
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("closing"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    rt.set_keyboard_inset(320.0);
    _ = rt.frame(0.0);

    rt.animate_keyboard_inset(0.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.125));
    assert!((rt.keyboard_inset() - 160.0).abs() < 1e-2);
    assert_eq!(rt.keyboard_inset_target(), 0.0);

    rt.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 430.0, 0.02);
    rt.touch(1, TouchPhase::Moved, 100.0, 740.0, 0.08);
    rt.touch(1, TouchPhase::Cancelled, 100.0, 740.0, 0.10);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!(!rt.core().host.keyboard_inset.has_interactive());
    assert_eq!(rt.keyboard_inset_target(), 0.0);
    assert!((rt.keyboard_inset() - 160.0).abs() < 1e-2);

    _ = rt.frame(0.25);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 0.0);
    assert_eq!(rt.keyboard_inset_target(), 0.0);
}

#[test]
fn touch_above_mid_open_keyboard_does_not_jump_inset_upward_and_cancel_restores_target() {
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("opening"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");

    // Advance 0 -> 320 linear opening animation 1/4 of the way to live inset 80 (live top = 772,
    // target top = 532).
    rt.animate_keyboard_inset(320.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.0625));
    assert!((rt.keyboard_inset() - 80.0).abs() < 1e-2);
    assert_eq!(rt.keyboard_inset_target(), 320.0);

    // Dragging into the future target band (y = 620, below 532) but above the live visible top
    // (772) must neither engage nor snap the keyboard inset upward.
    rt.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 430.0, 0.02);
    rt.touch(1, TouchPhase::Moved, 100.0, 620.0, 0.05);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!((rt.keyboard_inset() - 80.0).abs() < 1e-2);
    assert!(rt.core().host.keyboard_inset_animating());

    // Crossing the live visible keyboard edge (y = 792 > 772) engages smoothly at inset 60.
    rt.touch(1, TouchPhase::Moved, 100.0, 792.0, 0.08);
    assert!(rt.keyboard_interactive_dismiss_active());
    assert!((rt.keyboard_inset() - 60.0).abs() < 1e-2);
    assert!(!rt.core().host.keyboard_inset_animating());

    // Cancelling the drag restores the full settled target (320) without dismissing.
    rt.touch(1, TouchPhase::Cancelled, 100.0, 792.0, 0.10);
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!(!rt.keyboard_dismiss_requested());
    assert_eq!(rt.keyboard_inset_target(), 320.0);
    assert!(rt.core().host.keyboard_inset_animating());
    _ = rt.frame(0.30);
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 320.0);
    assert!(rt.state.focused);

    // A just-started animation at live inset 0 must not engage even below the viewport bottom.
    let mut tracker = KeyboardInsetTracker::default();
    assert!(tracker.animate_to(320.0, 0.25, KeyboardCurve::Linear, false));
    assert!(tracker.begin_interactive(400.0, 0.0));
    assert!(!tracker.update_interactive(860.0, 0.016, 852.0, 1.0));
    assert!(!tracker.is_interactive_engaged());
    assert!(tracker.is_animating());
}

#[test]
fn non_finite_and_non_monotonic_interactive_samples_keep_velocity_finite_and_fling_working() {
    let mut tracker = KeyboardInsetTracker::default();
    assert!(tracker.set_immediate(312.0));

    // Non-finite origin coordinates are rejected; non-finite start timestamps sanitize to 0.0.
    assert!(!tracker.begin_interactive(f32::NAN, 0.0));
    assert!(!tracker.begin_interactive(f32::INFINITY, 0.0));
    assert!(!tracker.has_interactive());
    assert!(tracker.begin_interactive(400.0, f64::NAN));
    assert_eq!(tracker.interactive.unwrap().last_time, 0.0);

    // Non-finite `y`, invalid `view_h`, and non-finite `time` never poison velocity or `last_time`.
    assert!(!tracker.update_interactive(f32::NAN, 0.016, 852.0, 1.0));
    assert!(!tracker.update_interactive(f32::INFINITY, 0.032, 852.0, 1.0));
    assert!(!tracker.update_interactive(600.0, 0.048, f32::NAN, 1.0));
    assert!(!tracker.update_interactive(600.0, 0.048, 0.0, 1.0));
    assert!(tracker.update_interactive(560.0, f64::NAN, 852.0, 1.0));
    assert!(tracker.is_interactive_engaged());
    assert!((tracker.current() - 292.0).abs() < 1e-3);
    assert_eq!(tracker.interactive.unwrap().last_time, 0.0);
    assert_eq!(tracker.interactive.unwrap().velocity_y, 0.0);
    assert!(!tracker.update_interactive(560.0, f64::INFINITY, 852.0, 1.0));
    assert_eq!(tracker.interactive.unwrap().last_time, 0.0);

    // Overflowing `inst_v` leaves `velocity_y` finite while still advancing `last_time`.
    tracker.interactive.as_mut().unwrap().last_y = -f32::MAX;
    assert!(tracker.update_interactive(f32::MAX, 10.0, 852.0, 1.0));
    let after_overflow = tracker.interactive.unwrap();
    assert!(after_overflow.velocity_y.is_finite());
    assert_eq!(after_overflow.velocity_y, 0.0);
    assert_eq!(after_overflow.last_time, 10.0);

    // Non-monotonic finite timestamps reset `last_time` so subsequent flings still compute velocity.
    assert!(tracker.update_interactive(560.0, 1.0, 852.0, 1.0));
    assert_eq!(tracker.interactive.unwrap().last_time, 1.0);
    assert_eq!(tracker.interactive.unwrap().velocity_y, 0.0);

    // Fast downward fling (40 pt / 0.02 s = 2000 pt/s, blended 1200 pt/s > 300 pt/s) above the
    // midpoint (inset 252 > 156) still commits dismissal.
    assert!(tracker.update_interactive(600.0, 1.02, 852.0, 1.0));
    let fling = tracker.interactive.unwrap();
    assert!(fling.velocity_y.is_finite() && fling.velocity_y > 300.0);
    assert_eq!(tracker.end_interactive(false, false), InteractiveEndOutcome::Dismissed);
    assert!(tracker.dismiss_requested());
    assert_eq!(tracker.target(), 0.0);
}

#[test]
fn paused_or_non_finite_time_scale_lets_runtime_rest_without_nan_and_resumes_cleanly() {
    let mut rt = Runtime::new(
        1.0_f32,
        |scale: &f32, cx: &mut Cx<f32>| {
            cx.time_scale(*scale);
            _ = cx.keyboard_inset();
            el().size(393.0, 852.0)
        },
        (393.0, 852.0),
        Env::default(),
    );
    assert!(!rt.frame(0.0));
    assert!(rt.rests());

    // Start 0 -> 320 linear over 0.25 s and advance 0.0625 s to 80.0.
    rt.animate_keyboard_inset(320.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.0625));
    let mid = rt.keyboard_inset();
    assert!((mid - 80.0).abs() < 1e-3, "expected 80.0, got {mid}");
    assert!(!rt.rests());
    assert_eq!(rt.core().waiting_work(), Some("a settle or window frame"));

    // Pausing via `Cx::time_scale(0.0)` parks the animation and lets the runtime rest with no wake.
    rt.update(|scale, _| *scale = 0.0);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.time_scale(), 0.0);
    assert!((rt.keyboard_inset() - mid).abs() < 1e-4);
    assert!(rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.core().waiting_work(), None);
    assert!(rt.rests());
    assert_eq!(rt.wake_deadline(), None);

    assert!(!rt.frame(0.25));
    assert!((rt.keyboard_inset() - mid).abs() < 1e-4);
    assert_eq!(rt.core().waiting_work(), None);
    assert!(rt.rests());
    assert_eq!(rt.wake_deadline(), None);

    // Non-finite or negative `time_scale` never produces `NaN` (including `0.0 * inf`) or wakes.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
        rt.core_mut().time_scale = bad;
        rt.core_mut().step_keyboard_inset(0.0);
        rt.core_mut().step_keyboard_inset(0.125);
        assert!(rt.keyboard_inset().is_finite(), "time_scale={bad} produced non-finite inset");
        assert!(
            (rt.keyboard_inset() - mid).abs() < 1e-4,
            "time_scale={bad} moved inset from {mid} to {}",
            rt.keyboard_inset()
        );
        assert!(rt.core().host.keyboard_inset_animating());
        assert_eq!(rt.core().waiting_work(), None, "time_scale={bad} blocked waiting_work");
        assert!(rt.rests(), "time_scale={bad} blocked rest");
    }

    // Resume via `Cx::time_scale(1.0)` and verify the animation finishes cleanly at 320.0.
    rt.core_mut().time_scale = 0.0;
    rt.update(|scale, _| *scale = 1.0);
    assert!(rt.frame(0.0));
    assert_eq!(rt.time_scale(), 1.0);
    assert!((rt.keyboard_inset() - mid).abs() < 1e-4);
    assert!(!rt.rests());

    assert!(rt.frame(0.0625));
    assert!((rt.keyboard_inset() - 160.0).abs() < 1e-3);
    assert!(!rt.frame(0.25));
    assert!(!rt.core().host.keyboard_inset_animating());
    assert_eq!(rt.keyboard_inset(), 320.0);
    assert_eq!(rt.keyboard_inset_target(), 320.0);
    assert_eq!(rt.core().waiting_work(), None);
    assert!(rt.rests());
}

#[test]
fn interactive_mode_falls_back_to_on_drag_when_host_unsupported() {
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("fallback"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.core_mut()
        .set_interactive_keyboard_mode(crate::runtime::InteractiveKeyboardMode::FallbackOnDrag);
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    rt.set_keyboard_inset(312.0);
    _ = rt.frame(0.0);

    // Starting a vertical drag above the keyboard immediately dismisses like OnDrag instead of
    // arming an inset-only interactive drag.
    rt.touch(1, TouchPhase::Started, 100.0, 300.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 340.0, 0.02);
    assert!(!rt.core().host.keyboard_inset.has_interactive());
    assert!(!rt.keyboard_interactive_dismiss_active());
    assert!(rt.take_keyboard_dismiss_request());
    assert_eq!(rt.core_mut().take_interactive_keyboard_command(), None);
}

#[test]
fn interactive_mode_host_driven_emits_commands_and_keeps_drag_alive_on_host_samples() {
    use crate::runtime::{InteractiveKeyboardCommand, InteractiveKeyboardMode};
    let mut rt = Runtime::new(
        ChatState {
            mode: KeyboardDismissMode::Interactive,
            draft: TextEdit::new("android"),
            focused: false,
            rows: 30,
        },
        chat_view,
        (393.0, 852.0),
        Env::default(),
    );
    rt.core_mut().set_interactive_keyboard_mode(InteractiveKeyboardMode::HostDriven);
    rt.window_focus(true);
    _ = rt.frame(0.0);
    focus_key(&mut rt, "composer");
    rt.set_keyboard_inset(312.0);
    _ = rt.frame(0.0);

    // Query helper matches only while the keyboard is open over an Interactive scroll viewport.
    assert!(rt.core().has_interactive_keyboard_dismiss_at(100.0, 300.0));
    assert!(!rt.core().has_interactive_keyboard_dismiss_at(f32::NAN, 300.0));

    // Drag across keyboard top edge (852 - 312 = 540) to y = 600 (inset 252).
    rt.touch(1, TouchPhase::Started, 100.0, 400.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 430.0, 0.02);
    assert_eq!(rt.core_mut().take_interactive_keyboard_command(), None);

    rt.touch(1, TouchPhase::Moved, 100.0, 600.0, 0.50);
    assert_eq!(
        rt.core_mut().take_interactive_keyboard_command(),
        Some(InteractiveKeyboardCommand::Update { inset: 252.0 })
    );

    // Live OS `onProgress` sample updates current inset without cancelling the engaged drag.
    rt.core_mut().set_host_keyboard_inset(250.0);
    assert!(rt.keyboard_interactive_dismiss_active());
    assert_eq!(rt.keyboard_inset(), 250.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);

    // Slow release above midpoint emits Finish { dismiss: false, .. }.
    rt.touch(1, TouchPhase::Ended, 100.0, 600.0, 1.00);
    assert!(matches!(
        rt.core_mut().take_interactive_keyboard_command(),
        Some(InteractiveKeyboardCommand::Finish { dismiss: false, duration_secs }) if duration_secs > 0.0
    ));
    assert!(!rt.keyboard_dismiss_requested());

    // Drag past midpoint and release emits Finish { dismiss: true, .. }.
    rt.set_keyboard_inset(312.0);
    rt.touch(2, TouchPhase::Started, 100.0, 400.0, 2.0);
    rt.touch(2, TouchPhase::Moved, 100.0, 430.0, 2.02);
    rt.touch(2, TouchPhase::Moved, 100.0, 740.0, 2.50);
    assert_eq!(
        rt.core_mut().take_interactive_keyboard_command(),
        Some(InteractiveKeyboardCommand::Update { inset: 112.0 })
    );
    rt.touch(2, TouchPhase::Ended, 100.0, 740.0, 2.80);
    assert!(matches!(
        rt.core_mut().take_interactive_keyboard_command(),
        Some(InteractiveKeyboardCommand::Finish { dismiss: true, duration_secs }) if duration_secs > 0.0
    ));
    assert!(rt.take_keyboard_dismiss_request());

    // Closed keyboard disables interactive hit-testing.
    rt.set_keyboard_inset(0.0);
    assert!(!rt.core().has_interactive_keyboard_dismiss_at(100.0, 300.0));
}
