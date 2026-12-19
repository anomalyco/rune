use std::collections::VecDeque;

use super::{AfterCommittedState, Batch, CommittedOutcome, MAX_PENDING};

#[test]
fn pop_next_ready_drains_batches_in_fifo_order() {
    let mut state = AfterCommittedState::default();
    assert!(
        state
            .push(Batch::AlreadyCurrentNextTurn {
                ready: true,
                ids: VecDeque::new()
            })
            .is_empty()
    );
    assert!(
        state
            .push(Batch::WaitingCommit {
                ids: VecDeque::new()
            })
            .is_empty()
    );
    assert!(
        state
            .push(Batch::CommittedNextTurn {
                ready: true,
                ids: VecDeque::new()
            })
            .is_empty()
    );
    assert!(state.is_empty());
    assert_eq!(state.len(), 0);

    assert!(
        state
            .push(Batch::AlreadyCurrentNextTurn {
                ready: false,
                ids: VecDeque::from([10, 20, 30]),
            })
            .is_empty()
    );
    assert!(
        state
            .push(Batch::WaitingCommit {
                ids: VecDeque::from([40, 50])
            })
            .is_empty()
    );
    assert_eq!(state.pop_next_ready(), None);

    state.on_new_turn();
    assert_eq!(state.pop_next_ready(), Some(10));
    assert_eq!(state.pop_next_ready(), Some(20));
    assert_eq!(state.pop_next_ready(), Some(30));
    assert_eq!(state.pop_next_ready(), None);
    assert_eq!(state.len(), 1);

    assert!(state.mark_waiting_committed());
    assert_eq!(state.pop_next_ready(), None);
    state.on_new_turn();
    assert_eq!(state.pop_next_ready(), Some(40));
    assert_eq!(state.pop_next_ready(), Some(50));
    assert_eq!(state.pop_next_ready(), None);
    assert!(state.is_empty());
}

#[test]
fn partially_popped_batch_preserves_order_across_promotion_and_eviction() {
    let mut state = AfterCommittedState::default();
    assert!(
        state
            .push(Batch::AlreadyCurrentNextTurn {
                ready: true,
                ids: VecDeque::from([1, 2, 3]),
            })
            .is_empty()
    );
    assert_eq!(state.pop_next_ready(), Some(1));
    assert!(state.promote_next_turn_to_waiting());
    assert_eq!(state.pop_next_ready(), None);

    let mut evicted = VecDeque::new();
    for i in 0..MAX_PENDING {
        let out = state.push(Batch::WaitingCommit {
            ids: VecDeque::from([100 + i as u64]),
        });
        if i + 1 < MAX_PENDING {
            assert!(out.is_empty());
        } else {
            evicted = out;
        }
    }
    assert_eq!(evicted, VecDeque::from([2, 3]));
    assert_eq!(state.len(), MAX_PENDING);

    let mut failed = Vec::new();
    state.fail_waiting(&mut failed);
    let expected: Vec<(u64, CommittedOutcome)> = (0..MAX_PENDING)
        .map(|i| (100 + i as u64, CommittedOutcome::NotCommitted))
        .collect();
    assert_eq!(failed, expected);
    assert!(state.is_empty());
}

#[test]
fn take_waiting_ids_and_fail_all_preserve_fifo_order() {
    let mut state = AfterCommittedState::default();
    assert!(
        state
            .push(Batch::AlreadyCurrentNextTurn {
                ready: true,
                ids: VecDeque::from([1, 2]),
            })
            .is_empty()
    );
    assert!(
        state
            .push(Batch::WaitingCommit {
                ids: VecDeque::from([3, 4])
            })
            .is_empty()
    );
    assert!(
        state
            .push(Batch::CommittedNextTurn {
                ready: false,
                ids: VecDeque::from([5, 6]),
            })
            .is_empty()
    );
    assert_eq!(state.pop_next_ready(), Some(1));
    assert_eq!(state.take_waiting_ids(), vec![3, 4]);

    let mut failed = Vec::new();
    state.fail_all(&mut failed);
    assert_eq!(
        failed,
        vec![
            (2, CommittedOutcome::NotCommitted),
            (5, CommittedOutcome::NotCommitted),
            (6, CommittedOutcome::NotCommitted),
        ]
    );
    assert!(state.is_empty());
}
