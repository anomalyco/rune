use super::{BuiltinLibEvent, BuiltinLibOutcome, BuiltinLibPhase, BuiltinLibState, step};

#[test]
fn cold_load_release_and_reload_transitions() {
    let mut state: BuiltinLibState<u32> = BuiltinLibState::default();
    assert_eq!(*state.phase(), BuiltinLibPhase::Cold);
    assert_eq!(state.generation(), 0);

    // Releasing while Cold keeps Cold and bumps generation to invalidate any in-flight load.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Cold);
    assert_eq!(state.generation(), 1);

    // Cold -> Loaded on matching generation.
    let gen1 = state.generation();
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: gen1, loaded: Some(1) }),
        BuiltinLibOutcome { library: Some(1), drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Loaded(1));

    // Concurrent load at same generation keeps existing handle and drops duplicate outside lock.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: gen1, loaded: Some(2) }),
        BuiltinLibOutcome { library: Some(1), drop_outside_lock: Some(2) },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Loaded(1));

    // Release transitions Loaded -> Cold, bumps generation, and hands back old handle for drop.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(1) },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Cold);
    assert_eq!(state.generation(), 2);

    // Subsequent lookup at new generation reloads lazily Cold -> Loaded.
    let gen2 = state.generation();
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: gen2, loaded: Some(3) }),
        BuiltinLibOutcome { library: Some(3), drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Loaded(3));
}

#[test]
fn stale_inflight_load_cannot_overwrite_cold_or_failed_after_release_or_disable() {
    // 1. Slow concurrent load starts at gen 0 while Cold; Release arrives before load finishes.
    let mut state: BuiltinLibState<u32> = BuiltinLibState::new();
    let stale_gen = state.generation();
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Cold);
    assert_ne!(state.generation(), stale_gen);

    // Stale load finishes later: must NOT install Loaded into Cold; drops stale lib outside lock.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: stale_gen, loaded: Some(10) }),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(10) },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Cold);

    // 2. Slow concurrent load starts at current gen; Disable arrives before load finishes.
    let before_disable_gen = state.generation();
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Disable),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Failed);
    assert_eq!(
        step(
            &mut state,
            BuiltinLibEvent::LoadFinished { load_gen: before_disable_gen, loaded: Some(11) },
        ),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(11) },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Failed);

    // 3. Disable while Loaded releases the cached library outside lock and latches Failed.
    let mut loaded = BuiltinLibState::new();
    let g = loaded.generation();
    assert_eq!(
        step(&mut loaded, BuiltinLibEvent::LoadFinished { load_gen: g, loaded: Some(42) }),
        BuiltinLibOutcome { library: Some(42), drop_outside_lock: None },
    );
    assert_eq!(
        step(&mut loaded, BuiltinLibEvent::Disable),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(42) },
    );
    assert_eq!(*loaded.phase(), BuiltinLibPhase::Failed);
}

#[test]
fn failed_load_latches_across_release_and_drops_late_load_outside_lock() {
    let mut state: BuiltinLibState<u32> = BuiltinLibState::new();
    let gen0 = state.generation();

    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: gen0, loaded: None }),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Failed);

    // Release must not clear permanent Failed state back to Cold.
    assert_eq!(
        step(&mut state, BuiltinLibEvent::Release),
        BuiltinLibOutcome { library: None, drop_outside_lock: None },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Failed);

    // A racing successful load arriving after Failed is dropped outside lock.
    let gen1 = state.generation();
    assert_eq!(
        step(&mut state, BuiltinLibEvent::LoadFinished { load_gen: gen1, loaded: Some(9) }),
        BuiltinLibOutcome { library: None, drop_outside_lock: Some(9) },
    );
    assert_eq!(*state.phase(), BuiltinLibPhase::Failed);

    // A racing failure arriving after another thread succeeded preserves Loaded.
    let mut loaded = BuiltinLibState::new();
    let g = loaded.generation();
    assert_eq!(
        step(&mut loaded, BuiltinLibEvent::LoadFinished { load_gen: g, loaded: Some(7) }),
        BuiltinLibOutcome { library: Some(7), drop_outside_lock: None },
    );
    assert_eq!(
        step(&mut loaded, BuiltinLibEvent::LoadFinished { load_gen: g, loaded: None }),
        BuiltinLibOutcome { library: Some(7), drop_outside_lock: None },
    );
    assert_eq!(*loaded.phase(), BuiltinLibPhase::Loaded(7));
}
