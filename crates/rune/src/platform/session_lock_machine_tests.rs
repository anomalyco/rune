use super::*;

fn effects_vec(effects: Effects<Effect>) -> Vec<Effect> {
    effects.into_iter().collect()
}

#[test]
fn full_lifecycle_locking_locked_hotplug_unlocking_idle() {
    let mut state = State::default();
    assert!(!state.is_active());
    assert!(!state.is_locked());

    // 1. Request lock
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 1, supported: true })),
        vec![Effect::CreateLock { lock_id: 1 }],
    );
    assert!(matches!(state, State::Locking { lock_id: 1, .. }));
    assert!(state.is_active());
    assert!(!state.is_locked());

    // 2. Attach primary output surface before `locked` and ack its first configure.
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 10, surface_id: 100 })),
        vec![Effect::CreateLockSurface { lock_id: 1, output_id: 10, surface_id: 100 }],
    );
    assert!(state.has_output(10));
    assert_eq!(
        effects_vec(step(
            &mut state,
            Event::SurfaceConfigured { surface_id: 100, serial: 41, width: 1920, height: 1080 },
        )),
        vec![Effect::AckConfigure { surface_id: 100, serial: 41, width: 1920, height: 1080 }],
    );
    assert_eq!(
        state.surface_for_output(10),
        Some(SurfaceEntry {
            output_id: 10,
            surface_id: 100,
            configured: true,
            last_serial: Some(41),
            size: Some((1920, 1080)),
        }),
    );

    // 3. Compositor confirms lock.
    assert_eq!(
        effects_vec(step(&mut state, Event::CompositorLocked { lock_id: 1 })),
        vec![Effect::EmitLocked],
    );
    assert!(state.is_locked());

    // 4. Hot-plug a second output while locked, attach and configure its lock surface.
    assert!(effects_vec(step(&mut state, Event::OutputAdded { output_id: 20 })).is_empty());
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 20, surface_id: 200 })),
        vec![Effect::CreateLockSurface { lock_id: 1, output_id: 20, surface_id: 200 }],
    );
    assert_eq!(
        effects_vec(step(
            &mut state,
            Event::SurfaceConfigured { surface_id: 200, serial: 55, width: 2560, height: 1440 },
        )),
        vec![Effect::AckConfigure { surface_id: 200, serial: 55, width: 2560, height: 1440 }],
    );
    assert_eq!(state.surfaces().len(), 2);

    // 5. Unplug the second output while locked: its surface detaches and lock stays held.
    assert_eq!(
        effects_vec(step(&mut state, Event::OutputRemoved { output_id: 20 })),
        vec![Effect::DetachOutputSurface { surface_id: 200, output_id: 20 }],
    );
    assert!(state.is_locked());
    assert!(!state.has_output(20));
    assert!(state.has_output(10));

    // 6. Explicit unlock stops presenting, sends unlock_and_destroy, and sends sync.
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestUnlock)),
        vec![
            Effect::StopPresenting { lock_id: 1 },
            Effect::UnlockAndDestroyLock { lock_id: 1 },
            Effect::SendUnlockSync { lock_id: 1 },
        ],
    );
    assert!(state.is_unlocking());
    assert!(!state.is_locked());

    // 7. Configure arriving while unlocking is ignored (no ack/commit after unlock).
    assert!(effects_vec(step(
        &mut state,
        Event::SurfaceConfigured { surface_id: 100, serial: 42, width: 1920, height: 1080 },
    ))
    .is_empty());

    // 8. Sync roundtrip answers -> Idle + Unlocked.
    assert_eq!(
        effects_vec(step(&mut state, Event::UnlockSyncDone { lock_id: 1 })),
        vec![Effect::EmitUnlocked],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn compositor_finished_before_locked_destroys_without_unlocking_and_allows_retry() {
    let mut state = State::default();
    let _ = step(&mut state, Event::RequestLock { lock_id: 1, supported: true });
    let _ = step(&mut state, Event::AttachSurface { output_id: 7, surface_id: 70 });

    let effects = effects_vec(step(&mut state, Event::CompositorFinished { lock_id: 1 }));
    assert_eq!(
        effects,
        vec![
            Effect::StopPresenting { lock_id: 1 },
            Effect::DestroyUnheldLock { lock_id: 1 },
            Effect::EmitFinished,
        ],
    );
    assert_eq!(state, State::Finished { lock_id: 1, refused: true });
    assert!(!effects.iter().any(|e| matches!(e, Effect::UnlockAndDestroyLock { .. })));

    // Subsequent RequestLock starts a fresh lock cycle.
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 2, supported: true })),
        vec![Effect::CreateLock { lock_id: 2 }],
    );
    assert!(matches!(state, State::Locking { lock_id: 2, .. }));
}

#[test]
fn compositor_finished_after_locked_uses_unlock_and_destroy_not_destroy() {
    let mut state = State::default();
    let _ = step(&mut state, Event::RequestLock { lock_id: 3, supported: true });
    let _ = step(&mut state, Event::CompositorLocked { lock_id: 3 });

    let effects = effects_vec(step(&mut state, Event::CompositorFinished { lock_id: 3 }));
    assert_eq!(
        effects,
        vec![
            Effect::StopPresenting { lock_id: 3 },
            Effect::UnlockAndDestroyLock { lock_id: 3 },
            Effect::EmitFinished,
        ],
    );
    assert_eq!(state, State::Finished { lock_id: 3, refused: false });
    assert!(!effects.iter().any(|e| matches!(e, Effect::DestroyUnheldLock { .. })));
}

#[test]
fn double_lock_guard_rejects_second_request_in_locking_locked_and_unlocking() {
    let mut state = State::default();
    let _ = step(&mut state, Event::RequestLock { lock_id: 1, supported: true });
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 2, supported: true })),
        vec![Effect::RejectDuplicate],
    );
    assert_eq!(state.lock_id(), Some(1));

    let _ = step(&mut state, Event::CompositorLocked { lock_id: 1 });
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 3, supported: true })),
        vec![Effect::RejectDuplicate],
    );
    assert!(state.is_locked());

    let _ = step(&mut state, Event::RequestUnlock);
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 4, supported: true })),
        vec![Effect::RejectDuplicate],
    );
    assert!(state.is_unlocking());
}

#[test]
fn unlock_before_locked_is_ignored_never_sending_invalid_unlock() {
    let mut state = State::default();
    assert!(effects_vec(step(&mut state, Event::RequestUnlock)).is_empty());

    let _ = step(&mut state, Event::RequestLock { lock_id: 1, supported: true });
    assert!(effects_vec(step(&mut state, Event::RequestUnlock)).is_empty());
    assert!(matches!(state, State::Locking { lock_id: 1, .. }));

    let _ = step(&mut state, Event::CompositorLocked { lock_id: 1 });
    let _ = step(&mut state, Event::RequestUnlock);
    assert!(effects_vec(step(&mut state, Event::RequestUnlock)).is_empty());
}

#[test]
fn duplicate_output_and_no_active_lock_surfaces_are_refused() {
    let mut state = State::default();
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 10 })),
        vec![Effect::RejectSurface { surface_id: 10, reason: SurfaceReject::NoActiveLock }],
    );

    let _ = step(&mut state, Event::RequestLock { lock_id: 1, supported: true });
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 11 })),
        vec![Effect::CreateLockSurface { lock_id: 1, output_id: 1, surface_id: 11 }],
    );
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 12 })),
        vec![Effect::RejectSurface { surface_id: 12, reason: SurfaceReject::DuplicateOutput }],
    );

    // Dropping the surface frees the output slot without unlocking the session.
    assert!(effects_vec(step(&mut state, Event::SurfaceDropped { surface_id: 11 })).is_empty());
    assert!(!state.has_output(1));
    assert_eq!(
        effects_vec(step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 13 })),
        vec![Effect::CreateLockSurface { lock_id: 1, output_id: 1, surface_id: 13 }],
    );
}

#[test]
fn dropping_a_lock_surface_while_locked_leaves_the_session_locked() {
    let mut state = State::default();
    let _ = step(&mut state, Event::RequestLock { lock_id: 5, supported: true });
    let _ = step(&mut state, Event::AttachSurface { output_id: 2, surface_id: 20 });
    let _ = step(&mut state, Event::CompositorLocked { lock_id: 5 });

    assert!(effects_vec(step(&mut state, Event::SurfaceDropped { surface_id: 20 })).is_empty());
    assert!(state.is_locked());
    assert!(state.surfaces().is_empty());
}

#[test]
fn duplicate_serial_and_zero_dimension_configure_are_ignored() {
    let mut state = State::default();
    let _ = step(&mut state, Event::RequestLock { lock_id: 1, supported: true });
    let _ = step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 10 });

    assert!(effects_vec(step(
        &mut state,
        Event::SurfaceConfigured { surface_id: 10, serial: 1, width: 0, height: 1080 },
    ))
    .is_empty());
    assert_eq!(
        effects_vec(step(
            &mut state,
            Event::SurfaceConfigured { surface_id: 10, serial: 9, width: 1920, height: 1080 },
        )),
        vec![Effect::AckConfigure { surface_id: 10, serial: 9, width: 1920, height: 1080 }],
    );
    assert!(effects_vec(step(
        &mut state,
        Event::SurfaceConfigured { surface_id: 10, serial: 9, width: 1920, height: 1080 },
    ))
    .is_empty());
}

#[test]
fn connection_failure_stops_presenting_and_emits_connection_lost_without_wire_requests() {
    for phase in ["locking", "locked", "unlocking"] {
        let mut state = State::default();
        let _ = step(&mut state, Event::RequestLock { lock_id: 7, supported: true });
        if phase == "locked" || phase == "unlocking" {
            let _ = step(&mut state, Event::CompositorLocked { lock_id: 7 });
        }
        if phase == "unlocking" {
            let _ = step(&mut state, Event::RequestUnlock);
        }
        let effects = effects_vec(step(&mut state, Event::ConnectionFailed));
        assert_eq!(
            effects,
            vec![Effect::StopPresenting { lock_id: 7 }, Effect::EmitConnectionLost],
            "phase={phase}",
        );
        assert_eq!(state, State::ConnectionLost, "phase={phase}");
        assert!(!state.is_active());
        assert!(!state.is_locked());
        assert!(!state.is_unlocking());

        // Subsequent ConnectionFailed is idempotent (no duplicate event).
        assert!(effects_vec(step(&mut state, Event::ConnectionFailed)).is_empty());

        // Subsequent RequestLock on a dead connection reports ConnectionLost, not Unsupported.
        assert_eq!(
            effects_vec(step(&mut state, Event::RequestLock { lock_id: 8, supported: true })),
            vec![Effect::EmitConnectionLost],
        );
        assert_eq!(state, State::ConnectionLost);

        // Surfaces cannot attach once the connection is lost.
        assert_eq!(
            effects_vec(step(&mut state, Event::AttachSurface { output_id: 1, surface_id: 99 })),
            vec![Effect::RejectSurface { surface_id: 99, reason: SurfaceReject::NoActiveLock }],
        );
    }
}

#[test]
fn connection_failure_while_idle_or_finished_records_connection_lost_silently() {
    let mut idle = State::default();
    assert!(effects_vec(step(&mut idle, Event::ConnectionFailed)).is_empty());
    assert_eq!(idle, State::ConnectionLost);
    assert_eq!(
        effects_vec(step(&mut idle, Event::RequestLock { lock_id: 1, supported: true })),
        vec![Effect::EmitConnectionLost],
    );

    let mut finished = State::default();
    let _ = step(&mut finished, Event::RequestLock { lock_id: 2, supported: true });
    let _ = step(&mut finished, Event::CompositorLocked { lock_id: 2 });
    let _ = step(&mut finished, Event::CompositorFinished { lock_id: 2 });
    assert!(effects_vec(step(&mut finished, Event::ConnectionFailed)).is_empty());
    assert_eq!(finished, State::ConnectionLost);
    assert_eq!(
        effects_vec(step(&mut finished, Event::RequestLock { lock_id: 3, supported: false })),
        vec![Effect::EmitConnectionLost],
    );
}

#[test]
fn unsupported_request_stays_idle_and_emits_unsupported() {
    let mut state = State::default();
    assert_eq!(
        effects_vec(step(&mut state, Event::RequestLock { lock_id: 1, supported: false })),
        vec![Effect::EmitUnsupported],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn repeated_lock_unlock_cycles_leave_no_stale_state() {
    let mut state = State::default();
    for cycle in 1..=100u64 {
        assert_eq!(
            effects_vec(step(&mut state, Event::RequestLock { lock_id: cycle, supported: true })),
            vec![Effect::CreateLock { lock_id: cycle }],
        );
        let _ = step(&mut state, Event::AttachSurface { output_id: 1, surface_id: cycle * 10 });
        let _ = step(
            &mut state,
            Event::SurfaceConfigured { surface_id: cycle * 10, serial: cycle as u32, width: 1920, height: 1080 },
        );
        let _ = step(&mut state, Event::CompositorLocked { lock_id: cycle });
        let _ = step(&mut state, Event::RequestUnlock);
        let _ = step(&mut state, Event::UnlockSyncDone { lock_id: cycle });
        assert_eq!(state, State::Idle);
    }
}
