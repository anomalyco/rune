use crate::KeyboardCurve;

use super::keyboard::{
    KeyboardNotification, curve_from_uikit_raw, keyboard_inset_from_rects,
    keyboard_notification_from_rects, objc_type_is_cgrect, sanitize_animation_duration,
    should_use_empty_input_view,
};
use super::machine::{Effect, Event, State, step};
use super::text::session::{SessionEffect, SessionManager, sample_runtime};

#[test]
fn docked_keyboard_reports_bottom_overlap_in_points() {
    let view = [0.0, 0.0, 393.0, 852.0];
    let kb = [0.0, 540.0, 393.0, 312.0];
    assert_eq!(keyboard_inset_from_rects(view, kb), 312.0);
}

#[test]
fn dismissed_or_non_overlapping_keyboard_reports_zero() {
    let view = [0.0, 0.0, 393.0, 852.0];
    // Below bottom edge (dismissed).
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 852.0, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 900.0, 393.0, 312.0]), 0.0);
    // Above top edge.
    assert_eq!(keyboard_inset_from_rects(view, [0.0, -312.0, 393.0, 312.0]), 0.0);
    // Side-by-side embedded view with no horizontal overlap.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 300.0, 800.0], [320.0, 500.0, 300.0, 300.0]), 0.0);
}

#[test]
fn partially_overlapping_embedded_view_clamps_to_view_height() {
    // Embedded view ends above screen bottom; keyboard extends past view bottom.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 393.0, 400.0], [0.0, 260.0, 393.0, 312.0]), 140.0);
    // Keyboard taller than the entire embedded view clamps to view height.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 393.0, 200.0], [0.0, -50.0, 393.0, 312.0]), 200.0);
}

#[test]
fn non_finite_or_empty_rects_report_zero() {
    let view = [0.0, 0.0, 393.0, 852.0];
    assert_eq!(keyboard_inset_from_rects(view, [0.0, f32::NAN, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 540.0, 393.0, f32::INFINITY]), 0.0);
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 0.0, 852.0], [0.0, 540.0, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 540.0, 393.0, 0.0]), 0.0);
}

#[test]
fn objc_type_validator_accepts_only_cgrect_encodings() {
    assert!(objc_type_is_cgrect("{CGRect={CGPoint=dd}{CGSize=dd}}"));
    assert!(objc_type_is_cgrect("{CGRect={CGPoint=ff}{CGSize=ff}}"));
    assert!(objc_type_is_cgrect("{?={?=dd}{?=dd}}"));
    assert!(!objc_type_is_cgrect("{CGPoint=dd}"));
    assert!(!objc_type_is_cgrect("{CGSize=dd}"));
    assert!(!objc_type_is_cgrect("q"));
    assert!(!objc_type_is_cgrect("d"));
    assert!(!objc_type_is_cgrect(""));
}

#[test]
fn notification_parser_extracts_begin_end_duration_and_curve() {
    let view = [0.0, 0.0, 393.0, 852.0];
    let offscreen = [0.0, 852.0, 393.0, 312.0];
    let docked = [0.0, 540.0, 393.0, 312.0];

    let show = keyboard_notification_from_rects(
        view,
        Some(offscreen),
        Some(docked),
        Some(0.25),
        Some(7),
        false,
    );
    assert_eq!(
        show,
        KeyboardNotification {
            begin_inset: 0.0,
            end_inset: 312.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        }
    );

    // Hide forces end_inset to 0 while keeping begin_inset, duration, and curve.
    let hide = keyboard_notification_from_rects(
        view,
        Some(docked),
        Some(docked),
        Some(0.25),
        Some(2),
        true,
    );
    assert_eq!(
        hide,
        KeyboardNotification {
            begin_inset: 312.0,
            end_inset: 0.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::EaseOut,
        }
    );

    assert_eq!(curve_from_uikit_raw(0), KeyboardCurve::EaseInOut);
    assert_eq!(curve_from_uikit_raw(1), KeyboardCurve::EaseIn);
    assert_eq!(curve_from_uikit_raw(2), KeyboardCurve::EaseOut);
    assert_eq!(curve_from_uikit_raw(3), KeyboardCurve::Linear);
    assert_eq!(curve_from_uikit_raw(7), KeyboardCurve::IosKeyboard);
    assert_eq!(sanitize_animation_duration(-0.5), 0.0);
    assert_eq!(sanitize_animation_duration(f64::NAN), 0.0);
    assert_eq!(sanitize_animation_duration(100.0), 5.0);
}

#[test]
fn ios_machine_emits_animated_keyboard_inset_and_snaps_under_reduced_motion_or_zero_duration() {
    let mut s = State::default();
    _ = step(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
    _ = step(&mut s, Event::frame_done(false, None));

    // Normal UIKit notification emits AnimateKeyboardInset and wakes display link.
    let fx: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 0.0,
            end: 312.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        fx,
        vec![
            Effect::AnimateKeyboardInset {
                target: 312.0,
                duration_secs: 0.25,
                curve: KeyboardCurve::IosKeyboard,
            },
            Effect::StartDisplayLink,
        ]
    );
    assert_eq!(s.keyboard_inset, 312.0);
    _ = step(&mut s, Event::frame_done(false, None));

    // Zero-duration hide snaps via SetKeyboardInset.
    let snap: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 312.0,
            end: 0.0,
            duration_secs: 0.0,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(snap, vec![Effect::SetKeyboardInset(0.0), Effect::StartDisplayLink]);
    _ = step(&mut s, Event::frame_done(false, None));

    // Reduce Motion enabled: even positive-duration notification snaps via SetKeyboardInset.
    _ = step(&mut s, Event::ReduceMotionChanged(true));
    _ = step(&mut s, Event::frame_done(false, None));
    let rm: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 0.0,
            end: 312.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(rm, vec![Effect::SetKeyboardInset(312.0), Effect::StartDisplayLink]);
}

#[test]
fn ios_machine_zero_duration_same_target_snaps_active_keyboard_inset_animation() {
    let mut s = State::default();
    _ = step(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
    _ = step(&mut s, Event::frame_done(false, None));

    // Start an animated show toward 312 pt.
    let anim: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 0.0,
            end: 312.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        anim,
        vec![
            Effect::AnimateKeyboardInset {
                target: 312.0,
                duration_secs: 0.25,
                curve: KeyboardCurve::IosKeyboard,
            },
            Effect::StartDisplayLink,
        ]
    );
    assert!(s.keyboard_inset_animating);

    // Still animating after a mid-flight frame.
    assert!(step(&mut s, Event::frame_done(true, None)).is_empty());
    assert!(s.keyboard_inset_animating);

    // A zero-duration event with the SAME target must snap immediately instead of being dropped.
    let snap: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 312.0,
            end: 312.0,
            duration_secs: 0.0,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(snap, vec![Effect::SetKeyboardInset(312.0)]);
    assert!(!s.keyboard_inset_animating);

    // Once snapped, a duplicate zero-duration event with the same target is deduplicated.
    assert!(step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 312.0,
            end: 312.0,
            duration_secs: 0.0,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .is_empty());

    // Direct immediate inset update with the same target while an animated hide is in flight
    // must also snap and stop animating.
    let hide: Vec<_> = step(
        &mut s,
        Event::KeyboardInsetAnimated {
            begin: 312.0,
            end: 0.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        hide,
        vec![Effect::AnimateKeyboardInset {
            target: 0.0,
            duration_secs: 0.25,
            curve: KeyboardCurve::IosKeyboard,
        }]
    );
    assert!(s.keyboard_inset_animating);

    let snap_hide: Vec<_> = step(&mut s, Event::KeyboardInsetChanged(0.0)).into_iter().collect();
    assert_eq!(snap_hide, vec![Effect::SetKeyboardInset(0.0)]);
    assert!(!s.keyboard_inset_animating);
    assert!(step(&mut s, Event::KeyboardInsetChanged(0.0)).is_empty());

    // Runtime-side sanity: applying the emitted SetKeyboardInset(312.0) mid-flight snaps
    // immediately and stops animating.
    let mut rt = crate::Runtime::new(
        (),
        |_: &(), cx: &mut crate::Cx<()>| {
            _ = cx.keyboard_inset();
            crate::el().size(393.0, 852.0)
        },
        (393.0, 852.0),
        crate::Env::default(),
    );
    assert!(!rt.frame(0.0));
    rt.animate_keyboard_inset(312.0, 0.25, KeyboardCurve::Linear);
    assert!(rt.frame(0.05));
    assert!(rt.keyboard_inset() > 0.0 && rt.keyboard_inset() < 312.0);
    rt.set_keyboard_inset(312.0);
    assert_eq!(rt.keyboard_inset(), 312.0);
    assert_eq!(rt.keyboard_inset_target(), 312.0);
    assert!(!rt.frame(0.0));
}

#[test]
fn session_manager_dismiss_active_resigns_once_and_reopens_on_field_tap() {
    struct FieldState {
        field: crate::edit::TextEdit,
    }
    let mut rt = crate::Runtime::new(
        FieldState {
            field: crate::edit::TextEdit::new("hi"),
        },
        |s: &FieldState, _| {
            crate::text_input(&s.field, crate::TextStyle::new(14.0, 400.0))
                .key("f")
                .on_edit(|st: &mut FieldState| &mut st.field)
                .size(200.0, 32.0)
        },
        (393.0, 852.0),
        crate::Env::default(),
    );
    rt.window_focus(true);
    _ = rt.frame(0.0);
    let (x, y) = rt.find("f").expect("field key exists");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    _ = rt.frame(0.0);

    let mut mgr = SessionManager::default();
    let open = mgr.sync(sample_runtime(rt.core_mut()));
    let id = mgr.active().expect("active text session").id;
    assert!(matches!(open.effects.as_slice(), [SessionEffect::OpenResponder { id: opened, .. }] if *opened == id));

    // Interactive/OnDrag dismiss emits DismissResponder once and ignores repeats.
    assert_eq!(mgr.dismiss_active(), Some(SessionEffect::DismissResponder { id }));
    assert_eq!(mgr.dismiss_active(), None);

    // Re-tapping the focused field reopens the responder.
    let mut snap = sample_runtime(rt.core_mut());
    snap.field_tap = true;
    let reopen = mgr.sync(snap);
    assert!(reopen
        .effects
        .iter()
        .any(|e| matches!(e, SessionEffect::ReopenResponder { id: reopened } if *reopened == id)));
}

#[test]
fn rune_view_empty_input_view_only_when_live_first_responder() {
    // Non-editable selection / idle RuneView: RuneView itself is first responder -> return empty
    // zero-sized UIView so iOS 26+ edit-menu overflow ("›") does not raise the software keyboard.
    assert!(should_use_empty_input_view(true, true));
    // Editable text field (`RuneTextInput`) or hosted native subview is first responder: UIKit
    // walks `inputView` up to `RuneView`, which must delegate to `super` (nil) so the system
    // keyboard still opens.
    assert!(!should_use_empty_input_view(false, true));
    // Tearing down or uninitialized RuneView never allocates or caches an empty input view.
    assert!(!should_use_empty_input_view(true, false));
    assert!(!should_use_empty_input_view(false, false));
}