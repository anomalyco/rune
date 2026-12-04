use super::*;

#[test]
fn create_and_destroy_on_toggle() {
    let mut s = State::default();
    assert!(!s.is_inhibiting());
    assert!(!s.is_ended());

    assert_eq!(step(&mut s, Event::Set { inhibit: false, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(s, State::Idle);

    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert!(s.is_inhibiting());

    // Asking again never creates a second inhibitor (prevents `already_inhibited`).
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
    assert!(s.is_inhibiting());

    assert_eq!(step(&mut s, Event::Set { inhibit: false, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert_eq!(s, State::Idle);

    // Releasing again never destroys twice.
    assert_eq!(step(&mut s, Event::Set { inhibit: false, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(s, State::Idle);
}

#[test]
fn missing_and_withdrawn_manager_behavior() {
    let mut s = State::default();
    // Without the manager, asking sends nothing.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: false }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(s, State::Idle);

    // Once the manager is advertised, asking creates an inhibitor.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert!(s.is_inhibiting());

    // Manager withdrawal while inhibiting keeps the existing inhibitor valid.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: false }).into_iter().collect::<Vec<_>>(), vec![]);
    assert!(s.is_inhibiting());

    // Releasing still destroys the inhibitor even when the manager is gone.
    assert_eq!(step(&mut s, Event::Set { inhibit: false, manager_available: false }).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert_eq!(s, State::Idle);

    // Asking again while withdrawn creates nothing.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: false }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(s, State::Idle);

    // Once the manager returns, asking creates a new inhibitor.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert!(s.is_inhibiting());
}

#[test]
fn watchdog_release_destroys_once_and_allows_clean_re_inhibit() {
    let mut s = State::default();
    // Watchdog release while idle sends nothing.
    assert_eq!(step(&mut s, Event::WatchdogRelease).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(s, State::Idle);

    // Create, then watchdog releases -> destroys once and returns to Idle (surface still live).
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert_eq!(step(&mut s, Event::WatchdogRelease).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert_eq!(s, State::Idle);

    // Follow-up disable or second watchdog release must not double-destroy.
    assert_eq!(step(&mut s, Event::WatchdogRelease).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(step(&mut s, Event::Set { inhibit: false, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);

    // Re-asking after recovery creates a fresh inhibitor cleanly.
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert!(s.is_inhibiting());

    // End destroys it once; subsequent watchdog release sends nothing.
    assert_eq!(step(&mut s, Event::End).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert!(s.is_ended());
    assert_eq!(step(&mut s, Event::WatchdogRelease).into_iter().collect::<Vec<_>>(), vec![]);
}

#[test]
fn end_destroys_once_and_blocks_future_creation() {
    let mut s = State::default();
    assert_eq!(step(&mut s, Event::End).into_iter().collect::<Vec<_>>(), vec![]);
    assert!(s.is_ended());
    assert_eq!(step(&mut s, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(step(&mut s, Event::End).into_iter().collect::<Vec<_>>(), vec![]);

    let mut active = State::default();
    assert_eq!(step(&mut active, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Create]);
    assert_eq!(step(&mut active, Event::End).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert!(active.is_ended());
    assert_eq!(step(&mut active, Event::End).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(step(&mut active, Event::Set { inhibit: true, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
    assert_eq!(step(&mut active, Event::Set { inhibit: false, manager_available: true }).into_iter().collect::<Vec<_>>(), vec![]);
}

#[test]
fn exhaustive_sequences_keep_at_most_one_inhibitor_destroyed_once() {
    let events = [
        Event::Set { inhibit: true, manager_available: true },
        Event::Set { inhibit: true, manager_available: false },
        Event::Set { inhibit: false, manager_available: true },
        Event::Set { inhibit: false, manager_available: false },
        Event::WatchdogRelease,
        Event::End,
    ];

    fn walk(state: State, live: u32, creates: u32, destroys: u32, depth: usize, events: &[Event]) {
        assert!(live <= 1, "at most one live inhibitor: state={state:?}, live={live}");
        assert_eq!(state.is_inhibiting(), live == 1);
        assert_eq!(creates, destroys + live);
        if state.is_ended() {
            assert_eq!(live, 0, "ended surface must hold no live inhibitor");
        }
        if depth == 0 {
            let mut end_state = state;
            let mut end_destroys = destroys;
            let mut end_live = live;
            for effect in step(&mut end_state, Event::End) {
                match effect {
                    Effect::Create => panic!("End must never create"),
                    Effect::Destroy => {
                        assert_eq!(end_live, 1, "Destroy without live inhibitor");
                        end_live -= 1;
                        end_destroys += 1;
                    }
                }
            }
            assert_eq!(end_live, 0);
            assert_eq!(creates, end_destroys);
            return;
        }
        for &ev in events {
            let mut next = state;
            let mut next_live = live;
            let mut next_creates = creates;
            let mut next_destroys = destroys;
            for effect in step(&mut next, ev) {
                match effect {
                    Effect::Create => {
                        assert!(!state.is_ended(), "created after End");
                        assert_eq!(next_live, 0, "created a second concurrent inhibitor");
                        next_live += 1;
                        next_creates += 1;
                    }
                    Effect::Destroy => {
                        assert_eq!(next_live, 1, "destroyed without live inhibitor");
                        next_live -= 1;
                        next_destroys += 1;
                    }
                }
            }
            walk(next, next_live, next_creates, next_destroys, depth - 1, events);
        }
    }

    walk(State::default(), 0, 0, 0, 5, &events);
}
