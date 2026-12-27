use super::{CHUNK_NAME, Effect, Event, State, should_request_on_deferred_flush, step};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

#[test]
fn chunk_name_matches_split_abi_slug_rules() {
    assert!(!CHUNK_NAME.is_empty() && CHUNK_NAME.len() <= 64);
    assert_ne!(CHUNK_NAME, "main");
    assert_ne!(CHUNK_NAME, "shared");
    let mut bytes = CHUNK_NAME.bytes();
    assert!(bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    assert!(bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'));
}

#[test]
fn coalesces_concurrent_requests_and_flushes_once_loaded() {
    let mut state = State::default();
    assert_eq!(state, State::Idle);

    assert_eq!(
        collect(&mut state, Event::Request { retry: false }),
        vec![Effect::EnqueueWaiter, Effect::StartLoad],
    );
    assert_eq!(state, State::Loading);

    assert_eq!(
        collect(&mut state, Event::Request { retry: true }),
        vec![Effect::EnqueueWaiter],
    );
    assert_eq!(state, State::Loading);

    assert_eq!(collect(&mut state, Event::Loaded), vec![Effect::FlushWaiters]);
    assert_eq!(state, State::Ready);

    assert!(collect(&mut state, Event::Request { retry: true }).is_empty());
    assert!(collect(&mut state, Event::Failed { retryable: true }).is_empty());
    assert_eq!(state, State::Ready);
}

#[test]
fn retries_transient_failure_only_on_demand_and_never_retries_stale() {
    let mut state = State::Loading;
    assert_eq!(
        collect(&mut state, Event::Failed { retryable: true }),
        vec![Effect::ClearWaiters],
    );
    assert_eq!(state, State::Failed { retryable: true });

    // Passive post-present/frame requests do not hammer a failed chunk.
    assert!(collect(&mut state, Event::Request { retry: false }).is_empty());
    assert_eq!(state, State::Failed { retryable: true });

    // Explicit consumer demand (focusin, Find, print) retries a transient failure.
    assert_eq!(
        collect(&mut state, Event::Request { retry: true }),
        vec![Effect::EnqueueWaiter, Effect::StartLoad],
    );
    assert_eq!(state, State::Loading);

    // Non-retryable failure (such as a stale build ID) stays failed even on demand.
    assert_eq!(
        collect(&mut state, Event::Failed { retryable: false }),
        vec![Effect::ClearWaiters],
    );
    assert!(collect(&mut state, Event::Request { retry: true }).is_empty());
    assert_eq!(state, State::Failed { retryable: false });
}

#[test]
fn shutdown_clears_waiters_and_preserves_ready_registration() {
    let mut loading = State::Loading;
    assert_eq!(collect(&mut loading, Event::Shutdown), vec![Effect::ClearWaiters]);
    assert_eq!(loading, State::Idle);

    // A late Loaded event after shutdown marks Ready without flushing cleared waiters.
    assert_eq!(collect(&mut loading, Event::Loaded), vec![Effect::ClearWaiters]);
    assert_eq!(loading, State::Ready);

    assert_eq!(collect(&mut loading, Event::Shutdown), vec![Effect::ClearWaiters]);
    assert_eq!(loading, State::Ready);
}

#[test]
fn deferred_flush_waits_for_present_unless_demanded_or_document() {
    assert!(!should_request_on_deferred_flush(false, false, false));
    assert!(should_request_on_deferred_flush(true, false, false));
    assert!(should_request_on_deferred_flush(false, true, false));
    assert!(should_request_on_deferred_flush(false, false, true));
}
