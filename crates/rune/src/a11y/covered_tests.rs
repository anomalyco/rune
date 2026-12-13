//! Pure state-machine tests for covered-window screen-reader refresh pacing (`a11y/covered.rs`).

use super::covered::{Effect, Event, INTERVAL_SECS, State, step};

fn collect(effects: crate::machine::Effects<Effect>) -> Vec<Effect> {
    effects.into_iter().collect()
}

#[test]
fn interval_matches_motion_max_defer() {
    assert_eq!(INTERVAL_SECS, crate::a11y::throttle::MOTION_MAX_DEFER.as_secs_f64());
    assert_eq!(INTERVAL_SECS, 1.0);
}

#[test]
fn idle_to_armed_to_build_now_to_idle_without_spin() {
    let mut state = State::default();
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);

    // First dirty covered wake arms a one-shot deadline at now + 1.0 s without building immediately.
    let eff = collect(step(&mut state, Event::CoveredWake { now: 10.0, eligible_dirty: true }));
    assert!(eff.is_empty());
    assert_eq!(state, State::Armed { due: 11.0 });
    assert_eq!(state.deadline(), Some(11.0));

    // Before due: stays armed at the original deadline with no build.
    let eff = collect(step(&mut state, Event::CoveredWake { now: 10.5, eligible_dirty: true }));
    assert!(eff.is_empty());
    assert_eq!(state, State::Armed { due: 11.0 });
    assert_eq!(state.deadline(), Some(11.0));

    // At due: disarms to Idle and emits BuildNow once.
    let eff = collect(step(&mut state, Event::CoveredWake { now: 11.0, eligible_dirty: true }));
    assert_eq!(eff, vec![Effect::BuildNow]);
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);

    // Clean wake afterwards stays Idle with no deadline (no spin).
    let eff = collect(step(&mut state, Event::CoveredWake { now: 11.0, eligible_dirty: false }));
    assert!(eff.is_empty());
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);
}

#[test]
fn twenty_rapid_wakes_coalesce_to_one_build_now() {
    let mut state = State::Idle;
    let mut builds = 0usize;

    for i in 0..20 {
        let now = f64::from(i) * 0.04; // 0.00 ..= 0.76 s
        builds += collect(step(&mut state, Event::CoveredWake { now, eligible_dirty: true })).len();
        assert_eq!(state.deadline(), Some(INTERVAL_SECS), "deadline stays pinned during burst");
    }
    assert_eq!(builds, 0, "no immediate builds during the 1 s coalescing window");

    builds += collect(step(&mut state, Event::CoveredWake { now: INTERVAL_SECS, eligible_dirty: true })).len();
    assert_eq!(builds, 1, "burst coalesces to exactly one BuildNow at due");
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);
}

#[test]
fn reset_and_clean_wake_clear_armed_deadline() {
    let mut state = State::Idle;
    assert!(collect(step(&mut state, Event::CoveredWake { now: 2.0, eligible_dirty: true })).is_empty());
    assert_eq!(state.deadline(), Some(3.0));

    // Clean covered wake disarms cleanly without firing.
    assert!(collect(step(&mut state, Event::CoveredWake { now: 2.4, eligible_dirty: false })).is_empty());
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);

    // Explicit Reset disarms cleanly.
    assert!(collect(step(&mut state, Event::CoveredWake { now: 4.0, eligible_dirty: true })).is_empty());
    assert_eq!(state.deadline(), Some(5.0));
    assert!(collect(step(&mut state, Event::Reset)).is_empty());
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);

    // Convenience helper disarms via Reset.
    assert!(collect(step(&mut state, Event::CoveredWake { now: 6.0, eligible_dirty: true })).is_empty());
    assert_eq!(state.deadline(), Some(7.0));
    state.reset();
    assert_eq!(state, State::Idle);
    assert_eq!(state.deadline(), None);
}
