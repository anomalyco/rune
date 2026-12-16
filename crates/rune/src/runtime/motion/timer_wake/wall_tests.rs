use super::*;
use crate::WakeKey;
use crate::time::UNIX_EPOCH;

#[test]
fn due_counts_fast_outs_when_empty() {
    let mut state = WallWakeState::default();
    assert!(!state.has_any());
    assert_eq!(state.due_counts(0.0), (0, 0, false));
    assert_eq!(state.due_counts(f64::NAN), (0, 0, false));
    assert_eq!(state.due_counts(f64::INFINITY), (0, 0, false));
    assert!(!state.drain_due_at(0.0));
}

#[test]
fn due_counts_tracks_armed_deadlines_and_returns_to_empty_after_drain() {
    let mut state = WallWakeState::default();
    let base = UNIX_EPOCH + Duration::from_secs(1_000);
    state.set_virtual_time(base, 0.0);
    assert!(!state.has_any());

    let mut mutations = 0_u64;
    state.insert_unkeyed(system_time_to_unix_ns(base + Duration::from_secs(5)));
    state.set_keyed(
        WakeKey::new(42),
        system_time_to_unix_ns(base + Duration::from_secs(10)),
        &mut mutations,
    );
    state.set_view_deadline(Some(system_time_to_unix_ns(base + Duration::from_secs(15))));
    assert!(state.has_any());
    assert_eq!(mutations, 1);

    assert_eq!(state.due_counts(4.0), (0, 0, false));
    assert_eq!(state.due_counts(5.0), (1, 0, false));
    assert_eq!(state.due_counts(10.0), (1, 1, false));
    assert_eq!(state.due_counts(15.0), (1, 1, true));

    assert!(state.drain_due_at(15.0));
    assert!(!state.has_any());
    assert_eq!(state.due_counts(15.0), (0, 0, false));
}
