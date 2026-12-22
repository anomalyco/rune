//! Fast unit tests for Windows UIA change-scratch pooling, `STRING_SCRATCH` rest/trim hooks,
//! stack-formatted `notification_activity_id`, and streaming child-list diffing.

use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use crate::NodeId;

use super::super::structure::{
    ACTIVE_TRIM_CAP, MAX_POOLED_SELECTION_ENTRIES, MAX_RETAINED_CAP, SelectionChanges,
    StructureChange, WINDOWS_CHANGE_HOOKS_REGISTERED, WINDOWS_CHANGE_REST_EPOCH,
    WINDOWS_CHANGE_SCRATCH, WindowsChangeScratch, WindowsChangeScratchGuard, diff_node_id_iters,
};
use super::super::util::{
    ACTIVE_TRIM_SCRATCH_CAPACITY, MAX_POOLED_BUFFERS, MAX_RETAINED_SCRATCH_CAPACITY,
    STRING_SCRATCH, STRING_SCRATCH_HOOKS_REGISTERED, STRING_SCRATCH_REST_EPOCH, StringBuffer,
};
use super::{ACTIVITY_ID_LEN, notification_activity_id, notification_activity_id_wide};

fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f).join().expect("worker thread panicked");
}

#[derive(Debug, Clone)]
struct ChangeStats {
    pending_ptr: *const NodeId,
    vecs: [(usize, usize); 2],
    hashes: [(usize, usize); 6],
    pool_len: usize,
    pool_cap: usize,
    pool_entries: Vec<(usize, usize, usize, usize)>,
}

fn change_stats() -> Option<ChangeStats> {
    WINDOWS_CHANGE_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some(ChangeStats {
                pending_ptr: s.pending_text_changed.as_ptr(),
                vecs: [
                    (s.pending_text_changed.len(), s.pending_text_changed.capacity()),
                    (s.structure.order.len(), s.structure.order.capacity()),
                ],
                hashes: [
                    (s.text_changed.len(), s.text_changed.capacity()),
                    (s.removed_ids.len(), s.removed_ids.capacity()),
                    (s.dirty_text_ancestors.len(), s.dirty_text_ancestors.capacity()),
                    (s.selection_changed.len(), s.selection_changed.capacity()),
                    (s.structure.newly_included.len(), s.structure.newly_included.capacity()),
                    (s.structure.changed.len(), s.structure.changed.capacity()),
                ],
                pool_len: s.selection_pool.len(),
                pool_cap: s.selection_pool.capacity(),
                pool_entries: s
                    .selection_pool
                    .iter()
                    .map(|e| (e.added_items.len(), e.added_items.capacity(), e.removed_items.len(), e.removed_items.capacity()))
                    .collect(),
            })
        })
        .ok()
        .flatten()
}

fn assert_change_clean_and_capped(stats: &ChangeStats, cap: usize) {
    for &(len, c) in &stats.vecs { assert!(len == 0 && c <= cap, "vec {len}/{c} > {cap}"); }
    let hcap = hash_usable_cap(cap);
    for &(len, c) in &stats.hashes { assert!(len == 0 && c <= hcap, "hash {len}/{c} > {hcap}"); }
    let pcap = cap.min(MAX_POOLED_SELECTION_ENTRIES);
    assert!(stats.pool_len <= pcap && stats.pool_cap <= pcap);
    for &(al, ac, rl, rc) in &stats.pool_entries { assert!(al == 0 && rl == 0 && ac <= hcap && rc <= hcap); }
}

fn change_epoch() -> u64 { WINDOWS_CHANGE_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }
fn string_epoch() -> u64 { STRING_SCRATCH_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }

fn string_stats() -> (usize, usize, Vec<(*const u16, usize, usize)>) {
    STRING_SCRATCH
        .try_with(|cell| {
            let pool = cell.borrow();
            (pool.len(), pool.capacity(), pool.iter().map(|b| (b.as_ptr(), b.len(), b.capacity())).collect())
        })
        .expect("STRING_SCRATCH accessible")
}

fn populate_change(g: &mut WindowsChangeScratchGuard, n: usize) {
    g.text_changed.reserve(n); g.pending_text_changed.reserve(n);
    g.removed_ids.reserve(n); g.dirty_text_ancestors.reserve(n);
    g.selection_changed.reserve(n); g.structure.newly_included.reserve(n);
    g.structure.changed.reserve(n); g.structure.order.reserve(n);
    g.text_changed.insert(NodeId(1)); g.pending_text_changed.push(NodeId(2));
    g.removed_ids.insert(NodeId(3)); g.dirty_text_ancestors.insert(NodeId(4));
    g.structure.newly_included.insert(NodeId(5));
    g.structure.changed.insert(NodeId(6), StructureChange::ChildrenInvalidated);
    g.structure.order.push(NodeId(6));
    let mut sel = SelectionChanges::default();
    sel.added_items.reserve(n); sel.added_items.insert(NodeId(7));
    sel.removed_items.reserve(n); sel.removed_items.insert(NodeId(8));
    g.selection_changed.insert(NodeId(9), sel);
}

#[test]
fn notification_activity_id_matches_reference_utf16() {
    let cases: [u64; 12] = [
        0, 1, 9, 10, 15, 16, 42, 0x0123_4567_89ab_cdef,
        u64::from(u32::MAX), u64::from(u32::MAX) + 1, u64::MAX - 1, u64::MAX,
    ];
    for id in cases {
        let expected: Vec<u16> = format!("rune.a11y.live.{id:016x}").encode_utf16().collect();
        assert_eq!(expected.len(), ACTIVITY_ID_LEN);
        assert_eq!(notification_activity_id_wide(NodeId(id)).as_slice(), expected.as_slice());
        let bstr = notification_activity_id(NodeId(id));
        assert_eq!(bstr.len(), ACTIVITY_ID_LEN);
        assert_eq!(bstr.as_wide(), expected.as_slice());
    }
}

fn ref_diff_node_ids(old: &[NodeId], new: &[NodeId]) -> Option<StructureChange> {
    let mut i = 0;
    while i < old.len() && i < new.len() && old[i] == new[i] { i += 1; }
    if i == old.len() && i == new.len() { return None; }
    if i == new.len() {
        return Some(if old.len() - i == 1 { StructureChange::ChildRemoved(old[i]) } else { StructureChange::ChildrenInvalidated });
    }
    if i == old.len() {
        return Some(if new.len() - i == 1 { StructureChange::ChildAdded(new[i]) } else { StructureChange::ChildrenInvalidated });
    }
    let (o_rest, n_rest) = (&old[i + 1..], &new[i + 1..]);
    if o_rest.first().copied() == Some(new[i]) && o_rest[1..] == *n_rest {
        Some(StructureChange::ChildRemoved(old[i]))
    } else if n_rest.first().copied() == Some(old[i]) && n_rest[1..] == *o_rest {
        Some(StructureChange::ChildAdded(new[i]))
    } else {
        Some(StructureChange::ChildrenInvalidated)
    }
}

struct CountingIter<'a> { items: &'a [Option<NodeId>], pos: usize, polls: usize }
impl Iterator for CountingIter<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        self.polls += 1;
        let item = self.items.get(self.pos).copied().flatten();
        if self.pos < self.items.len() { self.pos += 1; }
        item
    }
}

#[test]
fn diff_node_id_iters_matches_reference_and_streams() {
    let mut seqs: Vec<Vec<NodeId>> = vec![Vec::new()];
    let mut start = 0usize;
    for _ in 0..4 {
        let end = seqs.len();
        for idx in start..end {
            for id in 1u64..=3 {
                let mut next = seqs[idx].clone();
                next.push(NodeId(id));
                seqs.push(next);
            }
        }
        start = end;
    }
    for old in &seqs {
        for new in &seqs {
            assert_eq!(diff_node_id_iters(old.iter().copied(), new.iter().copied()), ref_diff_node_ids(old, new));
        }
    }
    // Non-fused iterator: never poll past the first `None`.
    let o_items = [Some(NodeId(1)), None, Some(NodeId(99))];
    let n_items = [Some(NodeId(2)), Some(NodeId(1)), None, Some(NodeId(88))];
    let mut oi = CountingIter { items: &o_items, pos: 0, polls: 0 };
    let mut ni = CountingIter { items: &n_items, pos: 0, polls: 0 };
    assert_eq!(diff_node_id_iters(&mut oi, &mut ni), Some(StructureChange::ChildAdded(NodeId(2))));
    assert_eq!((oi.polls, ni.polls), (2, 3));
    // Short-circuit immediately once neither single edit can match.
    let long_o = [Some(NodeId(1)), Some(NodeId(10)), Some(NodeId(11)), Some(NodeId(12))];
    let long_n = [Some(NodeId(2)), Some(NodeId(20)), Some(NodeId(21)), Some(NodeId(22))];
    let mut lo = CountingIter { items: &long_o, pos: 0, polls: 0 };
    let mut ln = CountingIter { items: &long_n, pos: 0, polls: 0 };
    assert_eq!(diff_node_id_iters(&mut lo, &mut ln), Some(StructureChange::ChildrenInvalidated));
    assert!(lo.polls <= 2 && ln.polls <= 2);
}

#[test]
fn change_scratch_reuses_caps_trims_and_rests() {
    on_fresh_thread(|| {
        { let _empty = WindowsChangeScratchGuard::take(); }
        assert!(WINDOWS_CHANGE_HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false));
        assert!(change_stats().is_none());

        let ptr = {
            let mut g = WindowsChangeScratchGuard::take();
            populate_change(&mut g, 64);
            assert!(g.pending_text_changed.capacity() <= MAX_RETAINED_CAP);
            g.pending_text_changed.as_ptr()
        };
        let stats = change_stats().expect("warm scratch parked");
        assert!(stats.pending_ptr == ptr && stats.pool_len == 1);
        assert_change_clean_and_capped(&stats, MAX_RETAINED_CAP);
        {
            let g2 = WindowsChangeScratchGuard::take();
            assert!(g2.pending_text_changed.as_ptr() == ptr && g2.pending_text_changed.capacity() >= 64);
            assert!(g2.text_changed.is_empty() && g2.removed_ids.is_empty() && g2.dirty_text_ancestors.is_empty());
            assert!(g2.selection_changed.is_empty() && g2.selection_pool.len() == 1);
            assert!(g2.structure.newly_included.is_empty() && g2.structure.changed.is_empty() && g2.structure.order.is_empty());
        }

        {
            let mut g = WindowsChangeScratchGuard::take();
            populate_change(&mut g, MAX_RETAINED_CAP * 4);
            for k in 0..(MAX_POOLED_SELECTION_ENTRIES + 2) {
                let mut sel = SelectionChanges::default();
                sel.added_items.reserve(MAX_RETAINED_CAP * 4);
                sel.added_items.insert(NodeId(k as u64));
                g.selection_changed.insert(NodeId(100 + k as u64), sel);
            }
        }
        if let Some(capped) = change_stats() { assert_change_clean_and_capped(&capped, MAX_RETAINED_CAP); }

        run_thread_rest_hooks();
        assert!(change_stats().is_none());
        { let mut g = WindowsChangeScratchGuard::take(); populate_change(&mut g, ACTIVE_TRIM_CAP * 4); }
        let ep = change_epoch();
        run_thread_trim_hooks();
        assert_eq!(change_epoch(), ep.wrapping_add(1));
        if let Some(trimmed) = change_stats() { assert_change_clean_and_capped(&trimmed, ACTIVE_TRIM_CAP); }
        let ep2 = change_epoch();
        run_thread_rest_hooks();
        assert_eq!(change_epoch(), ep2.wrapping_add(1));
        assert!(change_stats().is_none());

        WINDOWS_CHANGE_SCRATCH.with(|cell| {
            let mut dirty = WindowsChangeScratch::default();
            dirty.pending_text_changed.push(NodeId(999));
            dirty.removed_ids.insert(NodeId(998));
            *cell.borrow_mut() = Some(dirty);
        });
        let clean = WindowsChangeScratchGuard::take();
        assert!(clean.pending_text_changed.is_empty() && clean.removed_ids.is_empty());
        drop(clean);
        run_thread_rest_hooks();
    });
}

#[test]
fn change_scratch_epoch_reentrancy_and_contention() {
    on_fresh_thread(|| {
        for use_rest in [true, false] {
            for drop_a_first in [true, false] {
                run_thread_rest_hooks();
                let mut a = WindowsChangeScratchGuard::take();
                a.pending_text_changed.reserve(256);
                if use_rest { run_thread_rest_hooks(); } else { run_thread_trim_hooks(); }
                let mut b = WindowsChangeScratchGuard::take();
                b.pending_text_changed.reserve(128);
                let b_ptr = b.pending_text_changed.as_ptr();
                if drop_a_first {
                    drop(a); assert!(change_stats().is_none()); drop(b);
                } else {
                    drop(b); assert_eq!(change_stats().map(|s| s.pending_ptr), Some(b_ptr)); drop(a);
                }
                let parked = change_stats().expect("B must stay parked");
                assert!(parked.pending_ptr == b_ptr && parked.vecs[0].1 >= 128);
            }
            run_thread_rest_hooks();
            let mut a = WindowsChangeScratchGuard::take();
            a.pending_text_changed.reserve(128);
            if use_rest { run_thread_rest_hooks(); } else { run_thread_trim_hooks(); }
            drop(a);
            assert!(change_stats().is_none());
        }

        let mut outer = WindowsChangeScratchGuard::take();
        outer.pending_text_changed.reserve(64); outer.pending_text_changed.push(NodeId(1));
        let mut inner = WindowsChangeScratchGuard::take();
        inner.pending_text_changed.reserve(64); inner.pending_text_changed.push(NodeId(2));
        let inner_ptr = inner.pending_text_changed.as_ptr();
        assert_ne!(outer.pending_text_changed.as_ptr(), inner_ptr);
        assert_eq!(outer.pending_text_changed.as_slice(), [NodeId(1)].as_slice());
        drop(inner); drop(outer);
        assert_eq!(change_stats().map(|s| s.pending_ptr), Some(inner_ptr));

        run_thread_rest_hooks();
        let mut pre = WindowsChangeScratchGuard::take();
        pre.pending_text_changed.reserve(64);
        WINDOWS_CHANGE_SCRATCH.with(|cell| {
            let _hold = cell.borrow_mut();
            let mut nested = WindowsChangeScratchGuard::take();
            nested.pending_text_changed.reserve(64);
            drop(nested); drop(pre);
            let ep = change_epoch();
            run_thread_trim_hooks(); run_thread_rest_hooks();
            assert_eq!(change_epoch(), ep.wrapping_add(2));
        });
        assert!(change_stats().is_none());
    });
}

#[test]
fn string_scratch_lifecycle_hooks_and_contention() {
    on_fresh_thread(|| {
        { let _empty = StringBuffer::acquire(); }
        assert!(STRING_SCRATCH_HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false));
        assert_eq!(string_stats(), (0, 0, Vec::new()));

        let ptr = {
            let mut buf = StringBuffer::acquire();
            buf.reserve(128); buf.push(u16::from(b'A')); buf.as_ptr()
        };
        let buf = StringBuffer::acquire();
        assert!(buf.as_ptr() == ptr && buf.is_empty() && buf.capacity() >= 128);
        drop(buf);

        let mut pair = [StringBuffer::acquire(), StringBuffer::acquire()];
        for b in &mut pair { b.reserve(ACTIVE_TRIM_SCRATCH_CAPACITY * 4); b.push(u16::from(b'Z')); }
        drop(pair);
        let ep = string_epoch();
        run_thread_trim_hooks();
        assert_eq!(string_epoch(), ep.wrapping_add(1));
        let (len, outer_cap, items) = string_stats();
        assert!(len <= MAX_POOLED_BUFFERS && outer_cap <= MAX_POOLED_BUFFERS);
        for (_, buf_len, buf_cap) in items { assert!(buf_len == 0 && buf_cap <= ACTIVE_TRIM_SCRATCH_CAPACITY); }
        let ep2 = string_epoch();
        run_thread_rest_hooks();
        assert_eq!(string_epoch(), ep2.wrapping_add(1));
        assert_eq!(string_stats(), (0, 0, Vec::new()));

        for use_rest in [true, false] {
            for drop_a_first in [true, false] {
                run_thread_rest_hooks();
                let mut a = StringBuffer::acquire();
                a.reserve(MAX_RETAINED_SCRATCH_CAPACITY / 4);
                if use_rest { run_thread_rest_hooks(); } else { run_thread_trim_hooks(); }
                let mut b = StringBuffer::acquire();
                b.reserve(128);
                let b_ptr = b.as_ptr();
                if drop_a_first {
                    drop(a); assert_eq!(string_stats().0, 0); drop(b);
                } else {
                    drop(b); assert_eq!(string_stats().0, 1); drop(a);
                }
                let (parked_len, _, parked) = string_stats();
                assert!(parked_len == 1 && parked[0].0 == b_ptr && parked[0].2 >= 128);
            }
            run_thread_rest_hooks();
            let mut a = StringBuffer::acquire();
            a.reserve(128);
            if use_rest { run_thread_rest_hooks(); } else { run_thread_trim_hooks(); }
            drop(a);
            assert_eq!(string_stats(), (0, 0, Vec::new()));
        }

        let mut pre = StringBuffer::acquire();
        pre.reserve(128);
        STRING_SCRATCH.with(|cell| {
            let _hold = cell.borrow_mut();
            let mut nested = StringBuffer::acquire();
            nested.reserve(128);
            drop(nested); drop(pre);
            let cur = string_epoch();
            run_thread_trim_hooks(); run_thread_rest_hooks();
            assert_eq!(string_epoch(), cur.wrapping_add(2));
        });
        assert_eq!(string_stats(), (0, 0, Vec::new()));
    });
}

#[cfg(panic = "unwind")]
#[test]
fn scratch_pools_discard_on_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    on_fresh_thread(|| {
        assert!(catch_unwind(AssertUnwindSafe(|| {
            let mut g = WindowsChangeScratchGuard::take();
            populate_change(&mut g, 128);
            panic!("intentional unwind for WindowsChangeScratchGuard");
        }))
        .is_err());
        assert!(change_stats().is_none());

        assert!(catch_unwind(AssertUnwindSafe(|| {
            let mut b = StringBuffer::acquire();
            b.reserve(128);
            b.push(1);
            panic!("intentional unwind for StringBuffer");
        }))
        .is_err());
        assert_eq!(string_stats(), (0, 0, Vec::new()));
    });
}
