use std::collections::VecDeque;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_el::runtime_pods::frame::InlineU64s;

use super::{
    AfterCommittedState, Batch, CommittedOutcome, MAX_PENDING, MAX_RETAINED_BATCHES_CAP,
    MAX_RETAINED_COMPLETED_CAP, StoredBatch,
};
use crate::window::host::draw::quiet::{
    LoopPatchedGuard, recycle_loop_patched_scratch, take_loop_patched_scratch,
    with_loop_patched_scratch_borrowed_for_test,
};

fn run_on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    let handle = std::thread::spawn(f);
    match handle.join() {
        Ok(()) => {}
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[test]
fn inline_batches_one_two_and_three_plus_preserve_fifo_and_promotion() {
    let mut state = AfterCommittedState::default();
    assert_eq!(state.batches.capacity(), 0);
    assert_eq!(state.completed_scratch.capacity(), 0);

    // Empty batches of every variant are ignored without queueing.
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: true,
                ids: InlineU64s::new(),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::WaitingCommit {
                ids: InlineU64s::new(),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::CommittedNextTurn {
                ready: true,
                ids: InlineU64s::new(),
            })
            .is_empty()
    );
    assert!(state.is_empty());

    // Push 1-ID, 2-ID (both inline), and 3-ID (overflow) batches.
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: false,
                ids: InlineU64s::from_vec(vec![11_u64]),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: false,
                ids: InlineU64s::from_vec(vec![21_u64, 22_u64]),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::WaitingCommit {
                ids: InlineU64s::from_vec(vec![31_u64, 32_u64, 33_u64]),
            })
            .is_empty()
    );
    assert_eq!(state.len(), 3);
    assert!(state.has_pending_next_turn());
    assert!(state.has_waiting_commit());
    assert_eq!(state.pop_next_ready(), None);

    // Next turn delivers the 1-ID and 2-ID batches strictly in FIFO order.
    state.on_new_turn();
    assert_eq!(state.pop_next_ready(), Some(11_u64));
    assert_eq!(state.pop_next_ready(), Some(21_u64));
    assert_eq!(state.pop_next_ready(), Some(22_u64));
    assert_eq!(state.pop_next_ready(), None);
    assert_eq!(state.len(), 1);
    assert!(!state.has_pending_next_turn());
    assert!(state.has_waiting_commit());

    // Commit advances the 3-ID waiting batch; second call is a no-op.
    assert!(state.mark_waiting_committed());
    assert!(!state.mark_waiting_committed());
    assert_eq!(state.pop_next_ready(), None);

    // Mid-drain intervening mutation promotes the remaining IDs back to `WaitingCommit`.
    state.on_new_turn();
    assert_eq!(state.pop_next_ready(), Some(31_u64));
    assert!(state.promote_next_turn_to_waiting());
    assert!(!state.promote_next_turn_to_waiting());
    assert_eq!(state.pop_next_ready(), None);
    assert!(state.has_waiting_commit());
    assert!(!state.has_pending_next_turn());

    assert!(state.mark_waiting_committed());
    assert_eq!(state.pop_next_ready(), None);
    state.on_new_turn();
    assert_eq!(state.pop_next_ready(), Some(32_u64));
    assert_eq!(state.pop_next_ready(), Some(33_u64));
    assert_eq!(state.pop_next_ready(), None);
    assert!(state.is_empty());

    // Genuinely wrapped VecDeque (len 2 inline path and len 5 overflow path) keeps FIFO order.
    let mut wrapped_two = VecDeque::with_capacity(4);
    wrapped_two.push_front(3_u64);
    wrapped_two.push_back(4_u64);
    assert!(!wrapped_two.as_slices().1.is_empty());
    assert!(state.push(Batch::WaitingCommit { ids: wrapped_two }).is_empty());

    let mut wrapped_five = VecDeque::with_capacity(6);
    wrapped_five.push_front(3_u64);
    wrapped_five.push_front(2_u64);
    wrapped_five.push_back(4_u64);
    wrapped_five.push_back(5_u64);
    wrapped_five.push_back(6_u64);
    assert!(!wrapped_five.as_slices().1.is_empty());
    assert!(state.push(Batch::WaitingCommit { ids: wrapped_five }).is_empty());
    assert_eq!(
        state.take_waiting_ids(),
        vec![3_u64, 4_u64, 2_u64, 3_u64, 4_u64, 5_u64, 6_u64]
    );
    assert!(state.is_empty());
}

#[test]
fn max_pending_fifo_eviction_across_inline_and_overflow_batches() {
    let mut state = AfterCommittedState::default();
    assert!(
        state
            .push_stored(StoredBatch::WaitingCommit {
                ids: InlineU64s::from_one(1_u64),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: false,
                ids: InlineU64s::from_vec(vec![2_u64, 3_u64]),
            })
            .is_empty()
    );
    assert!(
        state
            .push_stored(StoredBatch::CommittedNextTurn {
                ready: false,
                ids: InlineU64s::from_vec(vec![4_u64, 5_u64, 6_u64, 7_u64]),
            })
            .is_empty()
    );
    for i in 3..MAX_PENDING {
        assert!(
            state
                .push_stored(StoredBatch::WaitingCommit {
                    ids: InlineU64s::from_one(100_u64 + i as u64),
                })
                .is_empty()
        );
    }
    assert_eq!(state.len(), MAX_PENDING);

    // Empty push at capacity must not evict the oldest batch.
    assert!(
        state
            .push_stored(StoredBatch::WaitingCommit {
                ids: InlineU64s::new(),
            })
            .is_empty()
    );
    assert_eq!(state.len(), MAX_PENDING);

    let e1 = state.push_stored(StoredBatch::WaitingCommit {
        ids: InlineU64s::from_one(1000_u64),
    });
    assert_eq!(e1.into_vec(), vec![1_u64]);

    let e2 = state.push_stored(StoredBatch::WaitingCommit {
        ids: InlineU64s::from_one(1001_u64),
    });
    assert_eq!(e2.into_vec(), vec![2_u64, 3_u64]);

    let e3 = state.push_stored(StoredBatch::WaitingCommit {
        ids: InlineU64s::from_one(1002_u64),
    });
    assert_eq!(e3.into_vec(), vec![4_u64, 5_u64, 6_u64, 7_u64]);
    assert_eq!(state.len(), MAX_PENDING);

    // Partially-popped ready front inline batch evicts only its unconsumed ID.
    state.clear();
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: true,
                ids: InlineU64s::from_vec(vec![90_u64, 91_u64]),
            })
            .is_empty()
    );
    assert_eq!(state.pop_next_ready(), Some(90_u64));
    for i in 1..MAX_PENDING {
        assert!(
            state
                .push_stored(StoredBatch::WaitingCommit {
                    ids: InlineU64s::from_one(200_u64 + i as u64),
                })
                .is_empty()
        );
    }
    let e4 = state.push_stored(StoredBatch::WaitingCommit {
        ids: InlineU64s::from_one(999_u64),
    });
    assert_eq!(e4.into_vec(), vec![91_u64]);
    assert_eq!(state.len(), MAX_PENDING);
}

#[test]
fn batches_capacity_shrinks_when_empty_past_retained_cap() {
    let mut state = AfterCommittedState::default();

    // 1. Drain via `pop_next_ready`.
    for i in 0..MAX_PENDING {
        assert!(
            state
                .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                    ready: true,
                    ids: InlineU64s::from_one(i as u64),
                })
                .is_empty()
        );
    }
    assert!(state.batches.capacity() >= MAX_PENDING);
    for i in 0..MAX_PENDING {
        assert_eq!(state.pop_next_ready(), Some(i as u64));
    }
    assert!(state.is_empty());
    assert!(state.batches.capacity() <= MAX_RETAINED_BATCHES_CAP);

    // 2. Drain via `fail_waiting` (with a trailing ready batch kept until popped).
    for i in 0..32_usize {
        assert!(
            state
                .push_stored(StoredBatch::WaitingCommit {
                    ids: InlineU64s::from_one(i as u64),
                })
                .is_empty()
        );
    }
    assert!(
        state
            .push_stored(StoredBatch::AlreadyCurrentNextTurn {
                ready: true,
                ids: InlineU64s::from_one(999_u64),
            })
            .is_empty()
    );
    assert!(state.batches.capacity() >= 33);
    let mut failed = Vec::new();
    state.fail_waiting(&mut failed);
    assert_eq!(failed.len(), 32);
    assert_eq!(state.len(), 1);
    assert_eq!(state.pop_next_ready(), Some(999_u64));
    assert!(state.batches.capacity() <= MAX_RETAINED_BATCHES_CAP);

    // 3. Drain via `fail_all`, `take_waiting_ids`, and `clear`.
    for mode in 0_u8..3_u8 {
        for i in 0..32_usize {
            assert!(
                state
                    .push_stored(StoredBatch::WaitingCommit {
                        ids: InlineU64s::from_one(i as u64),
                    })
                    .is_empty()
            );
        }
        assert!(state.batches.capacity() >= 32);
        match mode {
            0 => {
                failed.clear();
                state.fail_all(&mut failed);
                assert_eq!(failed.len(), 32);
            }
            1 => assert_eq!(state.take_waiting_ids().len(), 32),
            _ => state.clear(),
        }
        assert!(state.is_empty());
        assert!(state.batches.capacity() <= MAX_RETAINED_BATCHES_CAP);
    }

    // 4. Steady-state capacity `<= MAX_RETAINED_BATCHES_CAP` is retained when drained.
    for i in 0..4_usize {
        assert!(
            state
                .push_stored(StoredBatch::WaitingCommit {
                    ids: InlineU64s::from_one(i as u64),
                })
                .is_empty()
        );
    }
    let small_cap = state.batches.capacity();
    failed.clear();
    state.fail_all(&mut failed);
    if small_cap <= MAX_RETAINED_BATCHES_CAP {
        assert!(state.batches.capacity() >= small_cap);
    }
}

#[test]
fn completed_scratch_reuses_and_caps_at_limit() {
    let mut state = AfterCommittedState::default();
    assert_eq!(state.completed_scratch.capacity(), 0);

    let mut buf = state.take_completed_scratch();
    buf.reserve_exact(16);
    buf.push((1_u64, CommittedOutcome::NotCommitted));
    state.recycle_completed_scratch(buf);
    assert!(state.completed_scratch.is_empty());
    assert!(state.completed_scratch.capacity() >= 16);
    assert!(state.completed_scratch.capacity() <= MAX_RETAINED_COMPLETED_CAP);

    let mut reused = state.take_completed_scratch();
    assert!(reused.is_empty());
    assert!(reused.capacity() >= 16);
    let ptr = reused.as_ptr();
    for i in 0_u64..16_u64 {
        reused.push((i, CommittedOutcome::NotCommitted));
    }

    // Re-entrant take gets a fresh empty Vec; recycling larger buffer restores larger capacity.
    let mut inner = state.take_completed_scratch();
    assert_eq!(inner.capacity(), 0);
    inner.reserve_exact(8);
    state.recycle_completed_scratch(inner);
    state.recycle_completed_scratch(reused);
    assert_eq!(state.completed_scratch.as_ptr(), ptr);
    assert!(state.completed_scratch.capacity() >= 16);

    // Oversized spike buffer is trimmed down to `<= MAX_RETAINED_COMPLETED_CAP`.
    let ids: Vec<u64> = (0_u64..200_u64).collect();
    assert!(
        state
            .push_stored(StoredBatch::WaitingCommit {
                ids: InlineU64s::from_vec(ids),
            })
            .is_empty()
    );
    let mut spike = state.take_completed_scratch();
    state.fail_all(&mut spike);
    assert_eq!(spike.len(), 200);
    assert_eq!(spike[0], (0_u64, CommittedOutcome::NotCommitted));
    assert_eq!(spike[199], (199_u64, CommittedOutcome::NotCommitted));
    state.recycle_completed_scratch(spike);
    assert!(state.completed_scratch.is_empty());
    assert!(state.completed_scratch.capacity() <= MAX_RETAINED_COMPLETED_CAP);

    state.clear();
    assert!(state.completed_scratch.is_empty());
    assert!(state.completed_scratch.capacity() <= MAX_RETAINED_COMPLETED_CAP);
}

#[test]
fn loop_patched_scratch_reentrancy_trim_and_rest_hooks() {
    run_on_fresh_thread(|| {
        // Cold take starts empty with zero allocation; stray recycle before take is dropped.
        recycle_loop_patched_scratch(Vec::with_capacity(64));
        let mut first = take_loop_patched_scratch();
        assert!(first.is_empty());
        assert_eq!(first.capacity(), 0);

        first.extend_from_slice(&[1_u32, 2_u32, 3_u32]);
        first.reserve_exact(32);
        let first_cap = first.capacity();
        recycle_loop_patched_scratch(first);

        // Next take clears and reuses capacity; nested take gets a fresh empty Vec.
        // First recycle fills the empty slot; a later larger recycle does not overwrite it.
        let outer = take_loop_patched_scratch();
        assert!(outer.is_empty());
        assert!(outer.capacity() >= first_cap);
        let mut inner = take_loop_patched_scratch();
        assert!(inner.is_empty());
        assert_eq!(inner.capacity(), 0);
        inner.reserve_exact(128);
        let inner_cap = inner.capacity();
        assert!(inner_cap >= 128);
        let outer_ptr = outer.as_ptr();
        recycle_loop_patched_scratch(outer);
        recycle_loop_patched_scratch(inner);
        let mut reused = take_loop_patched_scratch();
        assert_eq!(reused.as_ptr(), outer_ptr);

        // Oversized buffer is capped at `MAX_RETAINED_CAP` (4096) on recycle.
        reused.reserve_exact(8_192);
        assert!(reused.capacity() >= 8_192);
        recycle_loop_patched_scratch(reused);
        let capped = take_loop_patched_scratch();
        assert!(capped.capacity() <= 4096);
        recycle_loop_patched_scratch(capped);

        // Small buffer (`<= ACTIVE_TRIM_CAP` = 64) remains warm across trim hooks.
        run_thread_rest_hooks();
        let mut small = take_loop_patched_scratch();
        small.reserve_exact(16);
        let small_cap = small.capacity();
        recycle_loop_patched_scratch(small);
        run_thread_trim_hooks();
        let mut after_small_trim = take_loop_patched_scratch();
        if small_cap <= 64 {
            assert!(after_small_trim.capacity() >= small_cap);
            assert!(after_small_trim.capacity() <= 64);
        }

        // Larger parked buffer trims down to `<= 64` on trim hooks, then evicts to 0 on rest hooks.
        after_small_trim.reserve_exact(256);
        assert!(after_small_trim.capacity() >= 256);
        recycle_loop_patched_scratch(after_small_trim);
        run_thread_trim_hooks();
        let after_trim = take_loop_patched_scratch();
        assert!(after_trim.capacity() <= 64);
        recycle_loop_patched_scratch(after_trim);

        let mut before_rest = take_loop_patched_scratch();
        before_rest.reserve_exact(32);
        recycle_loop_patched_scratch(before_rest);
        run_thread_rest_hooks();
        let after_rest = take_loop_patched_scratch();
        assert_eq!(after_rest.capacity(), 0);
        recycle_loop_patched_scratch(after_rest);

        // Active `RefCell::borrow_mut` contention never panics or overwrites the parked slot.
        let mut parked = take_loop_patched_scratch();
        parked.reserve_exact(48);
        let parked_cap = parked.capacity();
        recycle_loop_patched_scratch(parked);
        with_loop_patched_scratch_borrowed_for_test(|| {
            let mut nested = take_loop_patched_scratch();
            assert!(nested.is_empty());
            assert_eq!(nested.capacity(), 0);
            nested.reserve_exact(96);
            nested.push(7_u32);
            recycle_loop_patched_scratch(nested);
            recycle_loop_patched_scratch(Vec::with_capacity(96));
        });
        let intact = take_loop_patched_scratch();
        assert!(intact.capacity() >= parked_cap);
        recycle_loop_patched_scratch(intact);

        with_loop_patched_scratch_borrowed_for_test(|| {
            run_thread_trim_hooks();
            run_thread_rest_hooks();
        });
        run_thread_rest_hooks();
    });
}

#[test]
fn loop_patched_scratch_poison_and_trim_are_order_independent() {
    // 1. `take(A) -> rest -> take(B) -> recycle(A) -> recycle(B)`: both dropped, slot empty.
    run_on_fresh_thread(|| {
        let mut a = take_loop_patched_scratch();
        a.reserve_exact(64);
        run_thread_rest_hooks();
        let mut b = take_loop_patched_scratch();
        assert_eq!(b.capacity(), 0);
        b.reserve_exact(128);
        recycle_loop_patched_scratch(a);
        recycle_loop_patched_scratch(b);
        let next = take_loop_patched_scratch();
        assert_eq!(next.capacity(), 0);
        recycle_loop_patched_scratch(next);
    });

    // 2. `take(A) -> rest -> take(B) -> recycle(B) -> recycle(A)`: both dropped, slot empty.
    run_on_fresh_thread(|| {
        let mut a = take_loop_patched_scratch();
        a.reserve_exact(64);
        run_thread_rest_hooks();
        let mut b = take_loop_patched_scratch();
        assert_eq!(b.capacity(), 0);
        b.reserve_exact(128);
        recycle_loop_patched_scratch(b);
        recycle_loop_patched_scratch(a);
        let next = take_loop_patched_scratch();
        assert_eq!(next.capacity(), 0);
        recycle_loop_patched_scratch(next);
    });

    // 3. `take(A) -> rest -> recycle(A) -> take(C) -> recycle(C)`: `C` parks cleanly after depth 0.
    run_on_fresh_thread(|| {
        let mut a = take_loop_patched_scratch();
        a.reserve_exact(64);
        run_thread_rest_hooks();
        recycle_loop_patched_scratch(a);

        let mut c = take_loop_patched_scratch();
        assert_eq!(c.capacity(), 0);
        c.reserve_exact(48);
        let c_cap = c.capacity();
        let c_ptr = c.as_ptr();
        recycle_loop_patched_scratch(c);

        let reused = take_loop_patched_scratch();
        assert_eq!(reused.as_ptr(), c_ptr);
        assert!(reused.capacity() >= c_cap);
        recycle_loop_patched_scratch(reused);
        run_thread_rest_hooks();
    });

    // 4. `take(A) -> trim -> recycle(A)`: `A` is capped to `<= ACTIVE_TRIM_CAP` (64).
    run_on_fresh_thread(|| {
        let mut a = take_loop_patched_scratch();
        a.reserve_exact(256);
        assert!(a.capacity() >= 256);
        run_thread_trim_hooks();
        recycle_loop_patched_scratch(a);

        let trimmed = take_loop_patched_scratch();
        assert!(trimmed.capacity() <= 64);
        recycle_loop_patched_scratch(trimmed);
        run_thread_rest_hooks();
    });
}

#[test]
fn loop_patched_guard_balances_drop_into_vec_and_unwind() {
    run_on_fresh_thread(|| {
        // Normal drop recycles and decrements `IN_FLIGHT` back to 0.
        let mut g = LoopPatchedGuard::take();
        g.reserve_exact(64);
        let ptr = g.as_ptr();
        drop(g);
        let reused = take_loop_patched_scratch();
        assert_eq!(reused.as_ptr(), ptr);
        recycle_loop_patched_scratch(reused);

        // `into_vec` transfers ownership without decrementing `IN_FLIGHT` early (otherwise
        // recycling `owned` would be treated as an unmatched stray and dropped instead of parked).
        run_thread_rest_hooks();
        let mut g2 = LoopPatchedGuard::take();
        g2.reserve_exact(40);
        let ptr2 = g2.as_ptr();
        let owned = g2.into_vec();
        recycle_loop_patched_scratch(owned);
        let reused2 = take_loop_patched_scratch();
        assert_eq!(reused2.as_ptr(), ptr2);
        run_thread_rest_hooks();
        recycle_loop_patched_scratch(reused2);
        let after_rest = take_loop_patched_scratch();
        assert_eq!(after_rest.capacity(), 0);
        recycle_loop_patched_scratch(after_rest);

        // Panic unwind drops the buffer without parking, and returns `IN_FLIGHT` to 0 so a
        // subsequent `rest` does not poison future recycling.
        #[cfg(panic = "unwind")]
        {
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut g3 = LoopPatchedGuard::take();
                g3.reserve_exact(96);
                panic!("intentional unwind to verify LoopPatchedGuard balance");
            }));
            assert!(unwound.is_err());
            run_thread_rest_hooks();
            let mut clean = take_loop_patched_scratch();
            assert_eq!(clean.capacity(), 0);
            clean.reserve_exact(48);
            let ptr3 = clean.as_ptr();
            recycle_loop_patched_scratch(clean);
            let reused3 = take_loop_patched_scratch();
            assert_eq!(reused3.as_ptr(), ptr3);
            recycle_loop_patched_scratch(reused3);
        }
        run_thread_rest_hooks();
    });
}
