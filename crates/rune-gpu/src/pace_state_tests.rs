use super::{PaceThreadEvent, PaceThreadState, step};

#[test]
fn pace_thread_spawn_idle_exit_respawn_and_close() {
    let mut state: PaceThreadState<u32> = PaceThreadState::default();
    assert_eq!(state, PaceThreadState::Stopped);
    assert_eq!(state.running(), None);
    assert!(!state.is_running_with(|&w| w == 1));

    // IdleTimeout and Close while Stopped are no-ops.
    assert_eq!(step(&mut state, PaceThreadEvent::IdleTimeout), None);
    assert_eq!(step(&mut state, PaceThreadEvent::Close), None);
    assert_eq!(state, PaceThreadState::Stopped);

    // Stopped -> Running on lazy spawn.
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(1)), None);
    assert_eq!(state, PaceThreadState::Running(1));
    assert_eq!(state.running(), Some(&1));
    assert!(state.is_running_with(|&w| w == 1));
    assert!(!state.is_running_with(|&w| w == 2));

    // Running -> Stopped on idle timeout returns the retired waiter handle.
    assert_eq!(step(&mut state, PaceThreadEvent::IdleTimeout), Some(1));
    assert_eq!(state, PaceThreadState::Stopped);
    assert_eq!(state.running(), None);

    // Lazy respawn after idle exit.
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(2)), None);
    assert_eq!(state, PaceThreadState::Running(2));

    // Close returns the active waiter for off-lock shutdown and transitions to Stopped.
    assert_eq!(step(&mut state, PaceThreadEvent::Close), Some(2));
    assert_eq!(state, PaceThreadState::Stopped);

    // Spawning over an already-running waiter returns the displaced waiter to close.
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(3)), None);
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(4)), Some(3));
    assert_eq!(state, PaceThreadState::Running(4));
}

#[test]
fn stale_idle_timeout_guard_does_not_clobber_respawned_waiter() {
    let mut state: PaceThreadState<u32> = PaceThreadState::Stopped;
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(10)), None);

    // Waiter 10 exits idle; arm_pace_wake immediately respawns waiter 11.
    assert_eq!(step(&mut state, PaceThreadEvent::IdleTimeout), Some(10));
    assert_eq!(step(&mut state, PaceThreadEvent::Spawned(11)), None);

    // A stale identity check for waiter 10 must not transition Running(11) back to Stopped.
    assert!(!state.is_running_with(|&w| w == 10));
    assert!(state.is_running_with(|&w| w == 11));
    assert_eq!(state, PaceThreadState::Running(11));
}
