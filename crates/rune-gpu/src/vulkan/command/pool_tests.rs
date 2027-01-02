//! Unit tests for [`super::PoolRecycler`] retention cap, overflow handling, and trim behavior.

use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{MAX_IDLE_COMMAND_POOLS, PoolRecycler};

#[test]
fn default_cap_retains_and_reuses_multi_submission_batches() {
    assert_eq!(MAX_IDLE_COMMAND_POOLS, 16);
    let recycler: PoolRecycler<u64> = PoolRecycler::default();
    let next_id = Cell::new(1u64);
    let create = || -> Result<u64, ()> {
        let id = next_id.get();
        next_id.set(id + 1);
        Ok(id)
    };

    // Simulate 12 concurrent submissions completing together (previously overflowed the cap of 4).
    let batch: Vec<u64> = (0..12).map(|_| recycler.acquire_with(create).unwrap()).collect();
    assert_eq!(batch, (1..=12).collect::<Vec<_>>());
    assert_eq!(recycler.len(), 0);

    let mut resets = Vec::new();
    let mut destroyed = Vec::new();
    for pool in batch {
        recycler.recycle_with(pool, |p| resets.push(*p), |p| destroyed.push(p));
    }
    assert_eq!(recycler.len(), 12);
    assert_eq!(resets.len(), 12);
    assert!(destroyed.is_empty());

    // Next 12 acquires reuse every pooled entry in LIFO order with zero new allocations.
    let reused: Vec<u64> = (0..12)
        .map(|_| recycler.acquire_with(|| -> Result<u64, ()> { panic!("unexpected allocation") }).unwrap())
        .collect();
    assert_eq!(reused, (1..=12).rev().collect::<Vec<_>>());
    assert_eq!(recycler.len(), 0);
}

#[test]
fn overflow_beyond_cap_skips_reset_and_destroys_outside_lock() {
    let recycler: PoolRecycler<u64> = PoolRecycler::default();
    let mut resets = Vec::new();
    let mut destroyed = Vec::new();

    for id in 1..=(MAX_IDLE_COMMAND_POOLS as u64 + 4) {
        recycler.recycle_with(
            id,
            |p| {
                // Re-entering `len()` verifies the mutex is not held during `reset`.
                assert!(recycler.len() < MAX_IDLE_COMMAND_POOLS);
                resets.push(*p);
            },
            |p| {
                // Re-entering `len()` verifies the mutex is not held during `destroy`.
                assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS);
                destroyed.push(p);
            },
        );
    }

    assert_eq!(recycler.len(), MAX_IDLE_COMMAND_POOLS);
    assert_eq!(resets, (1..=MAX_IDLE_COMMAND_POOLS as u64).collect::<Vec<_>>());
    assert_eq!(
        destroyed,
        ((MAX_IDLE_COMMAND_POOLS as u64 + 1)..=(MAX_IDLE_COMMAND_POOLS as u64 + 4))
            .collect::<Vec<_>>()
    );
}

#[test]
fn concurrent_fill_during_reset_still_enforces_cap_outside_lock() {
    let recycler: PoolRecycler<u64> = PoolRecycler::new(2);
    recycler.push_for_test(1);

    let mut reset_called = false;
    let mut destroyed = Vec::new();
    recycler.recycle_with(
        99,
        |_| {
            reset_called = true;
            // Another thread fills the last slot while this pool is resetting off-lock.
            recycler.push_for_test(2);
        },
        |p| {
            assert_eq!(recycler.len(), 2);
            destroyed.push(p);
        },
    );

    assert!(reset_called);
    assert_eq!(destroyed, vec![99]);
    assert_eq!(recycler.len(), 2);
    assert_eq!(recycler.take_excess(0), vec![1, 2]);
}

#[test]
fn take_excess_trims_for_soft_and_rest_and_recovers_from_poison() {
    let recycler: PoolRecycler<u64> = PoolRecycler::default();
    for id in 1..=MAX_IDLE_COMMAND_POOLS as u64 {
        recycler.push_for_test(id);
    }

    let noop = recycler.take_excess(MAX_IDLE_COMMAND_POOLS);
    assert!(noop.is_empty() && noop.capacity() == 0);

    // Soft trim keeps 1 warm pool.
    let soft = recycler.take_excess(1);
    assert_eq!(soft, (2..=MAX_IDLE_COMMAND_POOLS as u64).collect::<Vec<_>>());
    assert_eq!(recycler.len(), 1);

    // Poisoning the leaf mutex still allows subsequent trim/reuse via `unwrap_or_else`.
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = recycler.pools.lock().unwrap();
        panic!("poison");
    }))
    .is_err());

    // Rest trim drains the final pool.
    let rest = recycler.take_excess(0);
    assert_eq!(rest, vec![1]);
    assert_eq!(recycler.len(), 0);
}
