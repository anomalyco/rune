//! Host-runnable tests for `platform::ios::text::undo` (shake-to-undo cooldown & alert choices,
//! three-finger swipe left/right undo/redo, three-finger tap / double-tap, cancellation) and
//! end-to-end `Runtime` undo/redo execution through `EditAction::Undo` / `EditAction::Redo`.

use crate::platform::ios::edit_actions::EditAction;
use crate::{Cx, El, Env, Key, KeyEvent, Runtime, TextEdit, TextStyle, TouchPhase, col, text_input};

use super::undo::{
    SHAKE_COOLDOWN_SECS, ShakeChoice, ShakePhase, THREE_FINGER_SWIPE_MIN_PT, ThreeFingerPhase,
    UI_EVENT_SUBTYPE_MOTION_SHAKE, UndoEffect, UndoEvent, UndoGestureState, step_undo,
};

#[test]
fn shake_to_undo_validates_subtype_history_cooldown_and_choices() {
    let mut state = UndoGestureState::default();

    // Non-shake motion subtype is ignored.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: 0,
            now_secs: 1.0,
            can_undo: true,
            can_redo: false,
        },
    );
    assert!(effs.is_empty());

    // Shake with neither undo nor redo history is ignored.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 1.0,
            can_undo: false,
            can_redo: false,
        },
    );
    assert!(effs.is_empty());

    // Valid shake enters Prompting and emits PresentShakeAlert.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 2.0,
            can_undo: true,
            can_redo: true,
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[UndoEffect::PresentShakeAlert {
            can_undo: true,
            can_redo: true,
        }]
    );
    assert!(matches!(state.shake, ShakePhase::Prompting { .. }));

    // Second shake while already prompting is ignored.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 2.1,
            can_undo: true,
            can_redo: true,
        },
    );
    assert!(effs.is_empty());

    // Confirming Undo performs EditAction::Undo and returns to Idle.
    let effs = step_undo(&mut state, UndoEvent::ShakeResolved(ShakeChoice::Undo));
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::Perform(EditAction::Undo)]);
    assert_eq!(state.shake, ShakePhase::Idle);

    // Shake within cooldown window is debounced.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 2.0 + SHAKE_COOLDOWN_SECS * 0.5,
            can_undo: false,
            can_redo: true,
        },
    );
    assert!(effs.is_empty());

    // Shake after cooldown prompts again; choosing Redo dispatches EditAction::Redo.
    let effs = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 2.0 + SHAKE_COOLDOWN_SECS + 0.1,
            can_undo: false,
            can_redo: true,
        },
    );
    assert_eq!(
        Vec::from_iter(effs).as_slice(),
        &[UndoEffect::PresentShakeAlert {
            can_undo: false,
            can_redo: true,
        }]
    );
    let effs = step_undo(&mut state, UndoEvent::ShakeResolved(ShakeChoice::Redo));
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::Perform(EditAction::Redo)]);

    // Choosing Cancel dismisses without performing Undo or Redo.
    let _ = step_undo(&mut state, UndoEvent::MotionEnded {
        subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
        now_secs: 4.0,
        can_undo: true,
        can_redo: false,
    });
    assert!(step_undo(&mut state, UndoEvent::ShakeResolved(ShakeChoice::Cancel)).is_empty());
    assert_eq!(state.shake, ShakePhase::Idle);

    // CancelAll while prompting dismisses the alert cleanly.
    let _ = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 5.0,
            can_undo: true,
            can_redo: false,
        },
    );
    let effs = step_undo(&mut state, UndoEvent::CancelAll);
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::DismissShakeAlert]);
    assert_eq!(state.shake, ShakePhase::Idle);
}

#[test]
fn three_finger_swipe_left_undoes_and_swipe_right_redoes_once_per_gesture() {
    let mut state = UndoGestureState::default();

    // Touch 1 & 2 do not claim touches (allow normal 1-finger scroll / 2-finger pinch).
    assert!(step_undo(&mut state, UndoEvent::Touch { id: 1, phase: TouchPhase::Started, x: 100.0, y: 200.0, time_secs: 1.0 }).is_empty());
    assert!(step_undo(&mut state, UndoEvent::Touch { id: 2, phase: TouchPhase::Started, x: 140.0, y: 200.0, time_secs: 1.01 }).is_empty());
    assert!(!state.claims_touches());

    // Touch 3 claims touches!
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 3, phase: TouchPhase::Started, x: 180.0, y: 200.0, time_secs: 1.02 });
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::ClaimTouches]);
    assert!(state.claims_touches());

    // Swipe left past threshold -> Undo fires once.
    let shift = -(THREE_FINGER_SWIPE_MIN_PT + 10.0);
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 1, phase: TouchPhase::Moved, x: 100.0 + shift, y: 202.0, time_secs: 1.1 });
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 2, phase: TouchPhase::Moved, x: 140.0 + shift, y: 202.0, time_secs: 1.1 });
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 3, phase: TouchPhase::Moved, x: 180.0 + shift, y: 202.0, time_secs: 1.1 });
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::Perform(EditAction::Undo)]);
    assert_eq!(state.three_finger, ThreeFingerPhase::Consumed);

    // Further movement in the same gesture does NOT double-fire.
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 3, phase: TouchPhase::Moved, x: 80.0, y: 202.0, time_secs: 1.15 });
    assert!(effs.is_empty());

    // Lifting all 3 fingers returns to Idle.
    for id in [1, 2, 3] {
        let _ = step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Ended, x: 80.0, y: 202.0, time_secs: 1.2 });
    }
    assert_eq!(state.three_finger, ThreeFingerPhase::Idle);
    assert!(!state.claims_touches());

    // Now swipe right -> Redo!
    for (id, x) in [(10, 100.0), (11, 140.0), (12, 180.0)] {
        let _ = step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Started, x, y: 200.0, time_secs: 2.0 });
    }
    let right = THREE_FINGER_SWIPE_MIN_PT + 15.0;
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 10, phase: TouchPhase::Moved, x: 100.0 + right, y: 200.0, time_secs: 2.1 });
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 11, phase: TouchPhase::Moved, x: 140.0 + right, y: 200.0, time_secs: 2.1 });
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 12, phase: TouchPhase::Moved, x: 180.0 + right, y: 200.0, time_secs: 2.1 });
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::Perform(EditAction::Redo)]);
}

#[test]
fn three_finger_tap_toggles_edit_menu_and_double_tap_undoes() {
    let mut state = UndoGestureState::default();

    // First 3-finger tap -> ToggleEditMenu.
    for (id, x) in [(1, 100.0), (2, 140.0), (3, 180.0)] {
        let _ = step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Started, x, y: 200.0, time_secs: 1.0 });
    }
    assert!(step_undo(&mut state, UndoEvent::Touch { id: 1, phase: TouchPhase::Ended, x: 101.0, y: 201.0, time_secs: 1.08 }).is_empty());
    assert!(step_undo(&mut state, UndoEvent::Touch { id: 2, phase: TouchPhase::Ended, x: 141.0, y: 201.0, time_secs: 1.09 }).is_empty());
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 3, phase: TouchPhase::Ended, x: 181.0, y: 201.0, time_secs: 1.10 });
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::ToggleEditMenu]);

    // Second 3-finger tap within double-tap window -> Perform(Undo).
    for (id, x) in [(4, 100.0), (5, 140.0), (6, 180.0)] {
        let _ = step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Started, x, y: 200.0, time_secs: 1.25 });
    }
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 4, phase: TouchPhase::Ended, x: 100.0, y: 200.0, time_secs: 1.32 });
    let _ = step_undo(&mut state, UndoEvent::Touch { id: 5, phase: TouchPhase::Ended, x: 140.0, y: 200.0, time_secs: 1.33 });
    let effs = step_undo(&mut state, UndoEvent::Touch { id: 6, phase: TouchPhase::Ended, x: 180.0, y: 200.0, time_secs: 1.34 });
    assert_eq!(Vec::from_iter(effs).as_slice(), &[UndoEffect::Perform(EditAction::Undo)]);

    // Vertical 3-finger drag triggers neither swipe nor tap.
    for (id, x) in [(7, 100.0), (8, 140.0), (9, 180.0)] {
        let _ = step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Started, x, y: 200.0, time_secs: 3.0 });
    }
    for (id, x) in [(7, 100.0), (8, 140.0), (9, 180.0)] {
        assert!(step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Moved, x, y: 280.0, time_secs: 3.1 }).is_empty());
        assert!(step_undo(&mut state, UndoEvent::Touch { id, phase: TouchPhase::Ended, x, y: 280.0, time_secs: 3.15 }).is_empty());
    }
    assert_eq!(state.three_finger, ThreeFingerPhase::Idle);
}

#[test]
fn runtime_edit_action_undo_and_redo_work_and_respect_secure_and_read_only() {
    #[derive(Default)]
    struct S {
        note: TextEdit,
        secret: TextEdit,
        ro: TextEdit,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(320.0, 200.0)
            .child(text_input(&s.note, st).key("note").w(280.0).h(44.0).on_edit(|s: &mut S| &mut s.note))
            .child(text_input(&s.secret, st).key("secret").w(280.0).h(44.0).on_edit(|s: &mut S| &mut s.secret))
            .child(text_input(&s.ro, st).key("ro").w(280.0).h(44.0).read_only(true).on_edit(|s: &mut S| &mut s.ro))
    }

    let mut secret = TextEdit::default();
    secret.set_secure(true);
    let mut rt = Runtime::new(
        S { note: TextEdit::default(), secret, ro: TextEdit::new("locked") },
        view,
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", false));
    rt.frame(0.0);

    assert!(!rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.can_perform_edit_action(EditAction::Redo));

    rt.key(KeyEvent::from(Key::Text("hello".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "hello");
    assert!(rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.can_perform_edit_action(EditAction::Redo));

    assert!(rt.perform_edit_action(EditAction::Undo));
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "");
    assert!(!rt.can_perform_edit_action(EditAction::Undo));
    assert!(rt.can_perform_edit_action(EditAction::Redo));

    assert!(rt.perform_edit_action(EditAction::Redo));
    rt.frame(0.0);
    assert_eq!(rt.state.note.text, "hello");

    // Secure field refuses undo/redo.
    rt.update(|_, tx| tx.focus("secret", false));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Text("pw".into())));
    rt.frame(0.0);
    assert!(!rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.perform_edit_action(EditAction::Undo));

    // Read-only field refuses undo/redo.
    rt.update(|_, tx| tx.focus("ro", false));
    rt.frame(0.0);
    assert!(!rt.can_perform_edit_action(EditAction::Undo));
    assert!(!rt.can_perform_edit_action(EditAction::Redo));
}

#[test]
fn app_shake_yields_to_undo_redo_prompt_and_cooldown() {
    use super::undo::should_forward_app_shake;
    let mut state = UndoGestureState::default();

    // Non-shake subtype is ignored.
    assert!(!should_forward_app_shake(&state, 0, 1.0, false, false));
    // Active undo or redo history keeps shake-to-undo priority.
    assert!(!should_forward_app_shake(&state, UI_EVENT_SUBTYPE_MOTION_SHAKE, 1.0, true, false));
    assert!(!should_forward_app_shake(&state, UI_EVENT_SUBTYPE_MOTION_SHAKE, 1.0, false, true));

    // No undo/redo history forwards to App::on_shake and respects cooldown once noted.
    assert!(should_forward_app_shake(&state, UI_EVENT_SUBTYPE_MOTION_SHAKE, 1.0, false, false));
    state.note_shake(1.0);
    assert!(!should_forward_app_shake(
        &state,
        UI_EVENT_SUBTYPE_MOTION_SHAKE,
        1.0 + SHAKE_COOLDOWN_SECS * 0.5,
        false,
        false,
    ));
    assert!(should_forward_app_shake(
        &state,
        UI_EVENT_SUBTYPE_MOTION_SHAKE,
        1.0 + SHAKE_COOLDOWN_SECS,
        false,
        false,
    ));

    // While a shake-to-undo alert is open, app shake is suppressed even if history cleared.
    let _ = step_undo(
        &mut state,
        UndoEvent::MotionEnded {
            subtype: UI_EVENT_SUBTYPE_MOTION_SHAKE,
            now_secs: 5.0,
            can_undo: true,
            can_redo: false,
        },
    );
    assert!(matches!(state.shake, ShakePhase::Prompting { .. }));
    assert!(!should_forward_app_shake(&state, UI_EVENT_SUBTYPE_MOTION_SHAKE, 10.0, false, false));
    let _ = step_undo(&mut state, UndoEvent::ShakeResolved(ShakeChoice::Cancel));
    assert!(should_forward_app_shake(&state, UI_EVENT_SUBTYPE_MOTION_SHAKE, 10.0, false, false));
}

#[test]
fn ios_screenshot_event_emits_only_when_attached_and_foreground() {
    use crate::platform::ios::machine::{Effect, Event, State, step};
    let mut s = State::default();
    assert!(step(&mut s, Event::Screenshot).is_empty());

    let _ = step(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert_eq!(Vec::from_iter(step(&mut s, Event::Screenshot)), vec![Effect::Screenshot]);

    let _ = step(&mut s, Event::Backgrounded);
    assert!(step(&mut s, Event::Screenshot).is_empty());
}