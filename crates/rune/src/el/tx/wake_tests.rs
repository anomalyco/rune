//! A handler's wake deadline: unrepresentable times never panic, never keep the window awake,
//! and keyed wakes coalesce last-write-wins in place without floating-point relative drift.

use std::time::Duration;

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
    assert_eq!(tx.wakes, [Duration::from_secs(31_536_000)]);

    // A reachable deadline still waits exactly as long as it asks.
    tx.wake_at(2.5);
    assert_eq!(tx.wakes[1], Duration::from_secs_f64(2.5));
    tx.wake_at(-5.0);
    assert_eq!(tx.wakes[2], Duration::ZERO, "a deadline already past wakes the next frame");
}

#[test]
fn wake_key_is_copy_const_and_round_trips_raw() {
    const KEY: WakeKey = WakeKey::new(42);
    let copy: WakeKey = KEY;
    assert_eq!(KEY, copy);
    assert_eq!(KEY.raw(), 42);
    assert_eq!(WakeKey::default().raw(), 0);
    assert_eq!(std::mem::size_of::<WakeKey>(), std::mem::size_of::<u64>());
}

#[test]
fn keyed_wake_coalesces_in_place_and_normalizes_deadlines() {
    const K1: WakeKey = WakeKey::new(1);
    const K2: WakeKey = WakeKey::new(2);

    let mut tx = Tx { clock: 1.234_567, ..Tx::default() };
    tx.wake_at_key(K1, 5.0);
    let cap_after_first = tx.cold().expect("boxed").keyed_wakes.capacity();
    assert_eq!(
        tx.cold().expect("boxed").keyed_wakes,
        [KeyedWake { key: K1, op: KeyedWakeOp::At(5.0) }],
        "wake_at_key preserves exact absolute deadline bits",
    );

    // Repeating or updating the same key reuses its slot with zero extra growth.
    for _ in 0..32 {
        tx.wake_at_key(K1, 5.0);
    }
    tx.wake_at_key(K1, 9.0);
    tx.wake_after_key(K1, Duration::from_millis(250));
    tx.cancel_wake(K1);
    let cold = tx.cold().expect("boxed");
    assert_eq!(cold.keyed_wakes, [KeyedWake { key: K1, op: KeyedWakeOp::Cancel }]);
    assert_eq!(cold.keyed_wakes.capacity(), cap_after_first);
    assert!(!tx.has_arming_wakes(), "cancel alone does not count as an arming wake");
    assert!(!tx.has_immediate_wake(tx.clock));

    // Re-arming after cancel wins inside the same Tx.
    tx.wake_at_key(K1, -0.0);
    assert_eq!(
        tx.cold().expect("boxed").keyed_wakes[0].op,
        KeyedWakeOp::At(0.0),
        "negative zero normalizes to +0.0",
    );
    match tx.cold().expect("boxed").keyed_wakes[0].op {
        KeyedWakeOp::At(d) => assert_eq!(d.to_bits(), 0.0_f64.to_bits()),
        other => panic!("expected At(0.0), got {other:?}"),
    }
    assert!(tx.has_arming_wakes());
    assert!(tx.has_immediate_wake(0.0));

    // Negative finite deadlines normalize to 0.0; unreachable finite deadlines clamp to clock + 1y.
    tx.wake_at_key(K1, -12.0);
    assert_eq!(tx.cold().expect("boxed").keyed_wakes[0].op, KeyedWakeOp::At(0.0));
    tx.wake_at_key(K2, f64::MAX);
    assert_eq!(
        tx.cold().expect("boxed").keyed_wakes[1],
        KeyedWake { key: K2, op: KeyedWakeOp::At(1.234_567 + 31_536_000.0) },
    );

    // Non-finite deadlines turn into explicit cancels so an earlier armed wake is dropped.
    for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        tx.wake_at_key(K1, 4.0);
        tx.wake_at_key(K1, bad);
        assert_eq!(
            tx.cold().expect("boxed").keyed_wakes[0].op,
            KeyedWakeOp::Cancel,
            "non-finite {bad:?} must cancel the key",
        );
    }

    // Immediate wake detection respects coalesced last-write-wins order.
    let mut imm = Tx { clock: 2.0, ..Tx::default() };
    imm.wake_after_key(K1, Duration::ZERO);
    assert!(imm.has_immediate_wake(2.0));
    imm.cancel_wake(K1);
    assert!(!imm.has_immediate_wake(2.0));
    imm.wake_at_key(K1, 1.5);
    assert!(imm.has_immediate_wake(2.0));
    imm.wake_at_key(K1, 2.5);
    assert!(!imm.has_immediate_wake(2.0));
}
