use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::super::{BatchGuard, DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES};
use super::TrackedDescriptorRegistry;

type GuardHandle = Arc<Mutex<BatchGuard>>;

fn ctx() -> DescriptorCtx {
    DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false }
}

fn park_raw_slot(
    reg: &mut TrackedDescriptorRegistry<u64>,
    key: u64,
    slots: &mut Vec<DescriptorSlot<PROJECTION_BYTES>>,
    commit: &mut DescriptorCommit,
    live: &mut Vec<(usize, Option<GuardHandle>)>,
    tag: u8,
) {
    let mut slot = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot.needs_upload(&[tag; PROJECTION_BYTES], ctx(), commit));
    let idx = slots.len();
    slots.push(slot);
    let guard = commit.take_pending().expect("pending batch guard");
    live.push((idx, Some(reg.park_raw(key, guard))));
}

#[test]
fn compact_promotes_overflow_in_fifo_order_including_after_wraparound() {
    let c = ctx();
    let mut commit = DescriptorCommit::default();
    let mut slots = Vec::new();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut live = Vec::new();

    for tag in 1..=6u8 {
        park_raw_slot(&mut reg, 7, &mut slots, &mut commit, &mut live, tag);
    }
    // Drop inline[1] (idx 1); parking idx 6 prunes dead raw guards and promotes overflow front (2).
    live[1].1 = None;
    park_raw_slot(&mut reg, 7, &mut slots, &mut commit, &mut live, 7);

    // Drop both inline slots (0, 2) and an interior overflow guard (4), then push past initial cap.
    live[0].1 = None;
    live[2].1 = None;
    live[4].1 = None;
    for tag in 8..=15u8 {
        park_raw_slot(&mut reg, 7, &mut slots, &mut commit, &mut live, tag);
    }
    // Drop the promoted inline pair (3, 5) so repeated pop_front/push_back exercises ring order.
    live[3].1 = None;
    live[5].1 = None;
    park_raw_slot(&mut reg, 7, &mut slots, &mut commit, &mut live, 16);

    let expected: Vec<usize> = live
        .iter()
        .filter_map(|(idx, arc)| arc.as_ref().map(|_| *idx))
        .collect();
    assert_eq!(expected, vec![6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);

    let mut guards = reg.take(&7).into_iter();
    for &want in &expected {
        assert!(!slots[want].is_confirmed_for(c), "slot {want} must wait its turn");
        guards.next().expect("surviving guard").complete();
        assert!(slots[want].is_confirmed_for(c), "slot {want} must complete in FIFO order");
    }
    assert!(guards.next().is_none());
    for (idx, arc) in &live {
        if arc.is_none() {
            assert!(!slots[*idx].is_confirmed_for(c), "dropped slot {idx} must stay unconfirmed");
        }
    }
}

#[test]
fn prune_dead_raw_and_recycle_overflow_enforce_deque_caps() {
    let mut commit = DescriptorCommit::default();
    let mut slots = Vec::new();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut live = Vec::new();

    for tag in 1..=3u8 {
        park_raw_slot(&mut reg, 11, &mut slots, &mut commit, &mut live, tag);
    }
    // Drop both inline guards while a single overflow guard remains.
    live[0].1 = None;
    live[1].1 = None;
    reg.prune_dead_raw();
    assert_eq!(reg.len(), 1);
    let cap = {
        let g = &reg.entries[0].2;
        assert!(g.inline[0].is_some() && g.inline[1].is_none() && g.overflow.is_empty());
        g.overflow_capacity()
    };
    assert!(cap > 0);

    // Dropping the final guard removes the entry and recycles its overflow VecDeque.
    live[2].1 = None;
    reg.prune_dead_raw();
    assert_eq!(reg.len(), 0);
    assert_eq!(reg.spare_overflow_len(), 1);

    // A fresh spill reuses the recycled deque.
    for tag in 4..=6u8 {
        park_raw_slot(&mut reg, 12, &mut slots, &mut commit, &mut live, tag);
    }
    assert_eq!(reg.spare_overflow_len(), 0);
    assert!(reg.entries[0].2.overflow_capacity() >= cap);

    // Empty and oversized deques are dropped; spare pool is bounded by MAX_SPARE_OVERFLOW.
    reg.recycle_overflow(VecDeque::new());
    reg.recycle_overflow(VecDeque::with_capacity(
        TrackedDescriptorRegistry::<u64>::MAX_RECYCLED_CAP + 1,
    ));
    assert_eq!(reg.spare_overflow_len(), 0);
    for _ in 0..(TrackedDescriptorRegistry::<u64>::MAX_SPARE_OVERFLOW + 2) {
        reg.recycle_overflow(VecDeque::with_capacity(4));
    }
    assert_eq!(reg.spare_overflow_len(), TrackedDescriptorRegistry::<u64>::MAX_SPARE_OVERFLOW);
}
