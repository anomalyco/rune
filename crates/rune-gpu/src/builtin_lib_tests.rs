use super::{BuiltinLibEvent, BuiltinLibOutcome, BuiltinLibState, step};

#[test]
fn cold_load_release_and_reload_transitions() {
    let mut state: BuiltinLibState<u32> = BuiltinLibState::default();
    assert_eq!(state, BuiltinLibState::Cold);

    // Releasing while Cold is a no-op.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(state, BuiltinLibState::Cold);

    // Cold -> Loaded on first successful load.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished(Some(1))),
        BuiltinLibOutcome { library: Some(1), drop_outside_lock: None },
    );
    assert_eq!(state, BuiltinLibState::Loaded(1));

    // Concurrent load while already Loaded keeps the existing handle and drops the duplicate outside lock.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished(Some(2))),
        BuiltinLibOutcome { library: Some(1), drop_outside_lock: Some(2) },
    );
    assert_eq!(state, BuiltinLibState::Loaded(1));

    // Release transitions Loaded -> Cold and hands back the library for off-lock drop.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(1) },
    );
    assert_eq!(state, BuiltinLibState::Cold);

    // Subsequent lookup reloads lazily Cold -> Loaded.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished(Some(3))),
        BuiltinLibOutcome { library: Some(3), drop_outside_lock: None },
    );
    assert_eq!(state, BuiltinLibState::Loaded(3));
}

#[test]
fn failed_load_latches_across_release_and_drops_late_load_outside_lock() {
    let mut state: BuiltinLibState<u32> = BuiltinLibState::Cold;

    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished(None)),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(state, BuiltinLibState::Failed);

    // Release must not clear permanent Failed state back to Cold.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(state, BuiltinLibState::Failed);

    // A racing successful load arriving after Failed is dropped outside lock.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished(Some(9))),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(9) },
    );
    assert_eq!(state, BuiltinLibState::Failed);

    // A racing failure arriving after another thread succeeded preserves Loaded.
    let mut loaded = BuiltinLibState::Loaded(7u32);
    assert_eq!(
        step(&mut loaded, BuiltinLibEvent::LoadFinished(None)),
        BuiltinLibOutcome { library: Some(7), drop_outside_lock: None },
    );
    assert_eq!(loaded, BuiltinLibState::Loaded(7));
}
