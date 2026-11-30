//! A handler's wake deadline: unrepresentable times never panic, and never keep the window awake.

use super::*;

#[test]
fn an_infinite_or_unrepresentable_deadline_never_panics() {
    let mut tx = Tx::default();
    tx.wake_at(f64::INFINITY);
    tx.wake_at(f64::NAN);
    tx.wake_at(f64::NEG_INFINITY);
    assert!(tx.wakes.is_empty(), "an infinite or NaN deadline can never fire");

    // A finite deadline past Duration's range waits a year instead of panicking.
    tx.wake_at(f64::MAX);
    assert_eq!(tx.wakes, [std::time::Duration::from_secs(31_536_000)]);

    // A reachable deadline still waits exactly as long as it asks.
    tx.wake_at(2.5);
    assert_eq!(tx.wakes[1], std::time::Duration::from_secs_f64(2.5));
    tx.wake_at(-5.0);
    assert_eq!(tx.wakes[2], std::time::Duration::ZERO, "a deadline already past wakes the next frame");
}
