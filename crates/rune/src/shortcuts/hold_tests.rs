use super::*;

#[test]
fn press_and_release_alternate_and_deduplicate_repeats() {
    let mut state = HoldState::Idle;
    assert_eq!(step(&mut state, HoldEvent::Press).into_iter().collect::<Vec<_>>(), vec![HoldEffect::Emit(ShortcutPhase::Pressed)]);
    assert_eq!(state, HoldState::Held);
    assert!(step(&mut state, HoldEvent::Press).is_empty());
    assert!(step(&mut state, HoldEvent::Press).is_empty());
    assert_eq!(state, HoldState::Held);
    assert_eq!(step(&mut state, HoldEvent::Release).into_iter().collect::<Vec<_>>(), vec![HoldEffect::Emit(ShortcutPhase::Released)]);
    assert_eq!(state, HoldState::Idle);
    assert!(step(&mut state, HoldEvent::Release).is_empty());
    assert_eq!(state, HoldState::Idle);
}

#[test]
fn cancel_synthesizes_release_only_when_held() {
    let mut state = HoldState::Idle;
    assert!(step(&mut state, HoldEvent::Cancel).is_empty());
    assert_eq!(state, HoldState::Idle);

    assert_eq!(step(&mut state, HoldEvent::Press).into_iter().collect::<Vec<_>>(), vec![HoldEffect::Emit(ShortcutPhase::Pressed)]);
    assert_eq!(step(&mut state, HoldEvent::Cancel).into_iter().collect::<Vec<_>>(), vec![HoldEffect::Emit(ShortcutPhase::Released)]);
    assert_eq!(state, HoldState::Idle);
    assert!(step(&mut state, HoldEvent::Cancel).is_empty());
}

#[test]
fn tracker_isolates_multiple_shortcuts_and_cleans_up_on_release_or_cancel() {
    let mut tracker = HoldTracker::default();
    let (a, b) = (ShortcutId(1), ShortcutId(2));

    assert_eq!(tracker.transition(a, ShortcutPhase::Released), None);
    assert_eq!(tracker.transition(a, ShortcutPhase::Pressed), Some(ShortcutPhase::Pressed));
    assert_eq!(tracker.transition(a, ShortcutPhase::Pressed), None);
    assert_eq!(tracker.transition(b, ShortcutPhase::Pressed), Some(ShortcutPhase::Pressed));

    assert_eq!(tracker.cancel(a), Some(ShortcutPhase::Released));
    assert_eq!(tracker.cancel(a), None);
    assert_eq!(tracker.transition(a, ShortcutPhase::Released), None);

    assert_eq!(tracker.transition(b, ShortcutPhase::Released), Some(ShortcutPhase::Released));
    assert_eq!(tracker.cancel(b), None);
}
