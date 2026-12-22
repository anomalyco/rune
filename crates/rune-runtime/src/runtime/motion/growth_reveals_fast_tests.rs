use std::cell::Cell;

use rune_core::growth::{FoldGlide, GrowTrack, substeps};
use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};
use rune_motion::{NodeId, Spring};

use super::super::reveal_phase::RevealPhase;
use super::super::tracks::{MotionState, reveals};
use super::{
    ACTIVE_TRIM_CAP, GROWTH_RUNS_REST_EPOCH, GROWTH_RUNS_SCRATCH, GrowthRun, GrowthRunsScratch,
    INDEX_THRESHOLD, MAX_RETAINED_CAP, park_scratch, with_growth_runs_scratch,
};
use crate::el::GrowthSpec;
use crate::runtime::HashMap;
use crate::runtime::node_index::NodeIndex;
use crate::runtime::types::Stack;

fn fold_track(from: f32, to: f32, duration: f32) -> GrowTrack {
    let mut g = GrowTrack::settled(from);
    let kind = FoldGlide { spring: Spring::new(duration, 0.0_f32), feather: Some(10.0_f32) };
    g.set_kind(false, false, Some((kind, f32::INFINITY)));
    g.retarget(to);
    g
}

fn paced_track(from: f32, to: f32) -> GrowTrack {
    let mut g = GrowTrack::settled(from);
    g.set_kind(true, false, None);
    g.retarget(to);
    g.set_kind(false, false, None);
    g
}

fn growth_stats() -> Option<[(usize, usize); 3]> {
    GROWTH_RUNS_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.order_pos.len(), s.order_pos.capacity()),
                (s.set_index.len(), s.set_index.capacity()),
                (s.block.len(), s.block.capacity()),
            ])
        })
        .ok()
        .flatten()
}

fn growth_epoch() -> u64 {
    GROWTH_RUNS_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64)
}

fn reveal_stats() -> Option<[(usize, usize); 2]> {
    reveals::CAP_REVEALS_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.kept_set.len(), s.kept_set.capacity()),
                (s.gone.len(), s.gone.capacity()),
            ])
        })
        .ok()
        .flatten()
}

fn reveal_epoch() -> u64 {
    reveals::CAP_REVEALS_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64)
}

#[test]
fn growth_commit_threshold_and_duplicate_first_occurrence() {
    run_thread_rest_hooks();
    let (a, b) = (NodeId(1u64), NodeId(2u64));
    let mut grows = HashMap::default();
    grows.insert(a, fold_track(0.0_f32, 24.0_f32, 0.25_f32));
    grows.insert(b, fold_track(0.0_f32, 24.0_f32, 0.25_f32));

    // At exactly `INDEX_THRESHOLD` (16), `commit` scans linearly and does not warm TLS.
    let mut at_thresh = vec![a, b];
    for n in 10u64..(10u64 + (INDEX_THRESHOLD as u64 - 2u64)) {
        at_thresh.push(NodeId(n));
    }
    assert_eq!(at_thresh.len(), INDEX_THRESHOLD);
    let mut run = GrowthRun::link(&[a, b], &grows).expect("link pair");
    assert!(run.commit(&at_thresh, &mut grows));
    assert!(growth_stats().is_none());

    // Above `INDEX_THRESHOLD` (17+), `order_pos` warms and keeps first-occurrence indices.
    let mut dup_intact = at_thresh.clone();
    dup_intact.extend([a, NodeId(999u64), b]);
    assert!(dup_intact.len() > INDEX_THRESHOLD);
    assert!(run.commit(&dup_intact, &mut grows));
    let stats = growth_stats().expect("order_pos warmed");
    assert_eq!(stats[0].0, 0usize);
    assert!(stats[0].1 >= dup_intact.len());
    assert_eq!(stats[1], (0usize, 0usize));
    assert_eq!(stats[2], (0usize, 0usize));

    // First occurrence of `a` is 0 and `b` is 3 (despite `a, b` adjacent at 2, 3), so run breaks.
    let mut dup_split = vec![a, NodeId(50u64), a, b];
    for n in 100u64..116u64 {
        dup_split.push(NodeId(n));
    }
    assert!(!run.commit(&dup_split, &mut grows));
    assert!(!run.commit(&dup_intact, &mut grows));
    run_thread_rest_hooks();
}

#[test]
fn link_growth_runs_pending_first_thresholds_duplicates_and_shut() {
    run_thread_rest_hooks();
    let mut motion = MotionState::new();
    let mut stack = Stack::default();
    let mut order = Vec::new();
    let mut opened = Vec::new();
    for i in 0u64..20u64 {
        let id = NodeId(i + 1u64);
        order.push(id);
        let dur = if i % 2u64 == 0u64 { 0.2_f32 } else { 0.4_f32 };
        motion.grows.insert(id, fold_track(0.0_f32, 20.0_f32, dur));
        if i < 16u64 {
            opened.push(id);
        }
    }
    // Single/alternating fold rows buffer in `pending_first` and never allocate `block` or `set_index`.
    motion.link_growth_runs(&mut stack, &order, &opened, &[]);
    assert!(stack.runs.is_empty());
    assert!(growth_stats().is_none());

    // `opened.len() == 17` warms `set_index` while still skipping `block` when no pair shares a fold.
    opened.push(NodeId(17u64));
    motion.link_growth_runs(&mut stack, &order, &opened, &[]);
    assert!(stack.runs.is_empty());
    let s17 = growth_stats().expect("set_index warmed above 16");
    assert_eq!(s17[1].0, 0usize);
    assert!(s17[1].1 >= 17usize);
    assert_eq!(s17[2], (0usize, 0usize));

    // Consecutive matching rows link into separate runs and warm `block`; duplicate `order` also links.
    run_thread_rest_hooks();
    let (f0, f1, f2, g0, g1, dup) = (
        NodeId(1u64),
        NodeId(2u64),
        NodeId(3u64),
        NodeId(4u64),
        NodeId(5u64),
        NodeId(6u64),
    );
    motion.grows.clear();
    for id in [f0, f1, f2] {
        motion.grows.insert(id, fold_track(0.0_f32, 18.0_f32, 0.2_f32));
    }
    for id in [g0, g1] {
        motion.grows.insert(id, fold_track(0.0_f32, 18.0_f32, 0.35_f32));
    }
    motion.grows.insert(dup, fold_track(0.0_f32, 18.0_f32, 0.5_f32));
    motion.link_growth_runs(&mut stack, &[f0, f1, f2, g0, g1, dup, dup], &[f0, f1, f2, g0, g1, dup], &[]);
    assert_eq!(stack.runs.len(), 3usize);
    assert_eq!(stack.runs[0].rows(), [f0, f1, f2].as_slice());
    assert_eq!(stack.runs[1].rows(), [g0, g1].as_slice());
    assert_eq!(stack.runs[2].rows(), [dup, dup].as_slice());
    let sblk = growth_stats().expect("block warmed");
    assert_eq!(sblk[2].0, 0usize);
    assert!(sblk[2].1 >= 2usize);

    // Existing runs with `order.len() > 16` warm `order_pos` while leaving `set_index` and `block` cold.
    run_thread_rest_hooks();
    let mut long_order = vec![f0, f1, f2];
    for n in 100u64..117u64 {
        long_order.push(NodeId(n));
    }
    motion.link_growth_runs(&mut stack, &long_order, &[], &[]);
    assert_eq!(stack.runs.len(), 1usize);
    assert_eq!(stack.runs[0].rows(), [f0, f1, f2].as_slice());
    let sp = growth_stats().expect("existing-run commit warmed order_pos");
    assert_eq!(sp[0].0, 0usize);
    assert!(sp[0].1 >= long_order.len());
    assert_eq!(sp[1], (0usize, 0usize));
    assert_eq!(sp[2], (0usize, 0usize));

    // Shut rows > 16 warm `set_index`, retarget to 0, and link consecutive fold rows.
    run_thread_rest_hooks();
    let shut_ids: Vec<NodeId> = (200u64..217u64).map(NodeId).collect();
    for &id in &shut_ids {
        motion.grows.insert(id, fold_track(24.0_f32, 24.0_f32, 0.2_f32));
    }
    stack.runs.clear();
    motion.link_growth_runs(&mut stack, &shut_ids, &[], &shut_ids);
    assert!(shut_ids.iter().all(|id| motion.grows[id].target == 0.0_f32));
    assert_eq!(stack.runs.len(), 1usize);
    assert_eq!(stack.runs[0].rows().len(), 17usize);
    let ss = growth_stats().expect("shut > 16 warmed set_index and block");
    assert!(ss[1].1 >= 17usize && ss[2].1 >= 17usize);

    // Shut rows still retarget to 0 when `order.len() <= 1` without touching TLS.
    run_thread_rest_hooks();
    let solo = NodeId(42u64);
    motion.grows.insert(solo, fold_track(30.0_f32, 30.0_f32, 0.2_f32));
    stack.runs.clear();
    motion.link_growth_runs(&mut stack, &[solo], &[], &[solo]);
    assert_eq!(motion.grows[&solo].target, 0.0_f32);
    assert!(growth_stats().is_none());
}

#[test]
fn step_growth_runs_uses_pooled_first_occurrence_order_index() {
    run_thread_rest_hooks();
    let (d0, d1, paced, r0, r1) = (
        NodeId(1u64),
        NodeId(2u64),
        NodeId(3u64),
        NodeId(4u64),
        NodeId(5u64),
    );
    let mut grows = HashMap::default();
    grows.insert(paced, paced_track(0.0_f32, 80.0_f32));
    for id in [d0, d1, r0, r1] {
        grows.insert(id, fold_track(0.0_f32, 30.0_f32, 0.26_f32));
    }
    // At `order.len() <= 16`, two waiting runs scan linearly and never warm TLS.
    let mut small = Stack::default();
    small.order = vec![paced, r0, r1, d0, d1];
    small.runs.push(GrowthRun::link(&[r0, r1], &grows).expect("small r"));
    small.runs.push(GrowthRun::link(&[d0, d1], &grows).expect("small d"));
    let (srows, sgrown) = MotionState::step_growth_runs(
        &mut small,
        &mut grows,
        substeps(1.0_f32 / 60.0_f32),
        GrowthSpec::default(),
    );
    assert_eq!(sgrown, 0.0_f32);
    assert!(srows.iter().all(|row| row.held));
    assert!(growth_stats().is_none());

    let mut stack = Stack::default();
    // `d0` appears at index 0 (before `paced` at index 5) and again at index 18.
    stack.order = vec![d0, d1, NodeId(10u64), NodeId(11u64), NodeId(12u64), paced];
    for n in 20u64..24u64 {
        stack.order.push(NodeId(n));
    }
    stack.order.extend([r0, r1]);
    for n in 30u64..36u64 {
        stack.order.push(NodeId(n));
    }
    stack.order.push(d0);
    assert!(stack.order.len() > INDEX_THRESHOLD);

    // Run 0 triggers linear scan (`seen = true`); run 1 builds `order_pos` and must read `d0 -> 0`.
    stack.runs.push(GrowthRun::link(&[r0, r1], &grows).expect("r run"));
    stack.runs.push(GrowthRun::link(&[d0, d1], &grows).expect("d run"));
    let (rows, grown) = MotionState::step_growth_runs(
        &mut stack,
        &mut grows,
        substeps(1.0_f32 / 60.0_f32),
        GrowthSpec::default(),
    );
    assert_eq!(rows.len(), 4usize);
    assert!(rows[0].held && rows[1].held);
    assert!(!rows[2].held && !rows[3].held);
    assert!(grown > 0.0_f32);
    let stats = growth_stats().expect("step warmed order_pos");
    assert_eq!(stats[0].0, 0usize);
    assert!(stats[0].1 >= stack.order.len());
    run_thread_rest_hooks();
}

#[test]
fn cap_reveals_fifo_descending_remount_threshold_reuse_and_empty_shrink() {
    run_thread_rest_hooks();
    let mut motion = MotionState::new();
    let mut idx = NodeIndex::default();
    for n in 1u64..=4u64 {
        motion.set_reveal_for_test(NodeId(n), RevealPhase::default());
        idx.insert(NodeId(n), n as usize);
    }
    // Unmount 1 and 3 together -> descending ID tie-break: [3, 1].
    idx.remove(&NodeId(1u64));
    idx.remove(&NodeId(3u64));
    motion.cap_reveals(&idx, 3usize);
    assert_eq!(motion.reveals_kept_slice(), [NodeId(3u64), NodeId(1u64)].as_slice());

    // Remount 1 (rescued) and unmount 2 and 4 -> [4, 2, 3].
    idx.insert(NodeId(1u64), 1usize);
    idx.remove(&NodeId(2u64));
    idx.remove(&NodeId(4u64));
    motion.cap_reveals(&idx, 3usize);
    assert_eq!(motion.reveals_kept_slice(), [NodeId(4u64), NodeId(2u64), NodeId(3u64)].as_slice());
    assert!(motion.has_reveal(NodeId(1u64)));

    // Unmount 1 again -> newest orphan [1, 4, 2]; oldest 3 evicted.
    idx.remove(&NodeId(1u64));
    motion.cap_reveals(&idx, 3usize);
    assert_eq!(motion.reveals_kept_slice(), [NodeId(1u64), NodeId(4u64), NodeId(2u64)].as_slice());
    assert!(!motion.has_reveal(NodeId(3u64)));

    // `reveals.is_empty()` shrinks `reveals_kept` back to capacity 0.
    motion.clear_reveals_for_test();
    motion.cap_reveals(&idx, 3usize);
    assert_eq!(motion.reveals_kept_len(), 0usize);
    assert_eq!(motion.reveals_kept_capacity(), 0usize);

    // `kept.len() == 16` stays linear (no `kept_set`); `17` warms `kept_set`; `splice` reuses alloc.
    run_thread_rest_hooks();
    idx.rebuild(32usize);
    for n in 1u64..=20u64 {
        motion.set_reveal_for_test(NodeId(n), RevealPhase::default());
        idx.insert(NodeId(n), n as usize);
    }
    for n in 1u64..=16u64 {
        idx.remove(&NodeId(n));
    }
    motion.cap_reveals(&idx, 32usize);
    run_thread_rest_hooks();
    motion.cap_reveals(&idx, 32usize);
    assert!(reveal_stats().is_none());

    idx.remove(&NodeId(17u64));
    motion.cap_reveals(&idx, 32usize);
    run_thread_rest_hooks();
    motion.cap_reveals(&idx, 32usize);
    let rstats = reveal_stats().expect("kept_set warmed above 16");
    assert_eq!(rstats[0].0, 0usize);
    assert!(rstats[0].1 >= 17usize);

    // Reserve slack via 24 orphans, remount 6, unmount 2 -> pointer stays identical on splice.
    for n in 1u64..=24u64 {
        motion.set_reveal_for_test(NodeId(n), RevealPhase::default());
        idx.remove(&NodeId(n));
    }
    motion.cap_reveals(&idx, 32usize);
    let ptr_before = motion.reveals_kept_slice().as_ptr();
    let cap_before = motion.reveals_kept_capacity();
    for n in 1u64..=6u64 {
        idx.insert(NodeId(n), n as usize);
    }
    motion.cap_reveals(&idx, 32usize);
    for n in 1u64..=2u64 {
        idx.remove(&NodeId(n));
    }
    motion.cap_reveals(&idx, 32usize);
    assert_eq!(motion.reveals_kept_len(), 20usize);
    assert_eq!(motion.reveals_kept_capacity(), cap_before);
    assert_eq!(motion.reveals_kept_slice().as_ptr(), ptr_before);
    assert_eq!(motion.reveals_kept_slice()[..2], [NodeId(2u64), NodeId(1u64)]);

    // `limit == 0` with only orphans drops all reveals and shrinks `reveals_kept` to 0.
    for n in 3u64..=6u64 {
        idx.remove(&NodeId(n));
    }
    motion.cap_reveals(&idx, 0usize);
    assert!(motion.reveals_is_empty());
    assert_eq!(motion.reveals_kept_capacity(), 0usize);
    run_thread_rest_hooks();
}

fn assert_tls_lifecycle() {
    run_thread_rest_hooks();
    assert!(growth_stats().is_none() && reveal_stats().is_none());
    let g_max = hash_usable_cap(MAX_RETAINED_CAP);
    let g_trim = hash_usable_cap(ACTIVE_TRIM_CAP);
    let r_max = hash_usable_cap(reveals::MAX_RETAINED_CAP);
    let r_trim = hash_usable_cap(reveals::ACTIVE_TRIM_CAP);

    with_growth_runs_scratch(|s| {
        s.order_pos.reserve(g_max + 64usize);
        s.set_index.reserve(g_max + 64usize);
        s.block.reserve(MAX_RETAINED_CAP + 64usize);
        s.order_pos.insert(NodeId(1u64), 0usize);
        s.set_index.insert(NodeId(1u64));
        s.block.push(NodeId(1u64));
    });
    reveals::with_cap_reveals_scratch(|s| {
        s.kept_set.reserve(r_max + 64usize);
        s.gone.reserve(reveals::MAX_RETAINED_CAP + 64usize);
        s.kept_set.insert(NodeId(1u64));
        s.gone.push(NodeId(1u64));
    });

    let gw = growth_stats().expect("growth warm");
    assert_eq!([gw[0].0, gw[1].0, gw[2].0], [0usize, 0usize, 0usize]);
    assert!(gw[0].1 <= g_max && gw[1].1 <= g_max && gw[2].1 <= MAX_RETAINED_CAP);
    assert!(gw[0].1 > g_trim && gw[1].1 > g_trim && gw[2].1 > ACTIVE_TRIM_CAP);

    let rw = reveal_stats().expect("reveal warm");
    assert_eq!([rw[0].0, rw[1].0], [0usize, 0usize]);
    assert!(rw[0].1 <= r_max && rw[1].1 <= reveals::MAX_RETAINED_CAP);
    assert!(rw[0].1 > r_trim && rw[1].1 > reveals::ACTIVE_TRIM_CAP);

    let (ge, re) = (growth_epoch(), reveal_epoch());
    run_thread_trim_hooks();
    assert_eq!(growth_epoch(), ge.wrapping_add(1u64));
    assert_eq!(reveal_epoch(), re.wrapping_add(1u64));
    let gt = growth_stats().expect("growth trimmed");
    assert!(gt[0].1 > 0usize && gt[0].1 <= g_trim);
    assert!(gt[1].1 > 0usize && gt[1].1 <= g_trim);
    assert!(gt[2].1 > 0usize && gt[2].1 <= ACTIVE_TRIM_CAP);
    let rt = reveal_stats().expect("reveal trimmed");
    assert!(rt[0].1 > 0usize && rt[0].1 <= r_trim);
    assert!(rt[1].1 > 0usize && rt[1].1 <= reveals::ACTIVE_TRIM_CAP);
    run_thread_trim_hooks();
    assert_eq!(growth_stats(), Some(gt));
    assert_eq!(reveal_stats(), Some(rt));

    // Re-entrant checkout isolates outer state from inner checkout.
    with_growth_runs_scratch(|outer| {
        outer.order_pos.insert(NodeId(7u64), 3usize);
        with_growth_runs_scratch(|inner| {
            assert!(inner.order_pos.is_empty());
            inner.order_pos.insert(NodeId(8u64), 4usize);
        });
        assert_eq!(outer.order_pos.get(&NodeId(7u64)), Some(&3usize));
        assert!(!outer.order_pos.contains_key(&NodeId(8u64)));
    });
    reveals::with_cap_reveals_scratch(|outer| {
        outer.kept_set.insert(NodeId(7u64));
        reveals::with_cap_reveals_scratch(|inner| {
            assert!(inner.kept_set.is_empty());
            inner.kept_set.insert(NodeId(8u64));
        });
        assert!(outer.kept_set.contains(&NodeId(7u64)));
        assert!(!outer.kept_set.contains(&NodeId(8u64)));
    });

    // Borrow contention falls back cleanly without panicking.
    GROWTH_RUNS_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            with_growth_runs_scratch(|s| s.block.push(NodeId(9u64)));
        })
        .expect("growth TLS");
    reveals::CAP_REVEALS_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            reveals::with_cap_reveals_scratch(|s| s.gone.push(NodeId(9u64)));
        })
        .expect("reveal TLS");

    let (ge_rest, re_rest) = (growth_epoch(), reveal_epoch());
    run_thread_rest_hooks();
    assert_eq!(growth_epoch(), ge_rest.wrapping_add(1u64));
    assert_eq!(reveal_epoch(), re_rest.wrapping_add(1u64));
    assert!(growth_stats().is_none() && reveal_stats().is_none());

    // In-flight trim/rest discards returning scratch; stale direct `park_scratch` is rejected.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_growth_runs_scratch(|s| {
            s.order_pos.reserve(16usize);
            hook();
        });
        reveals::with_cap_reveals_scratch(|s| {
            s.kept_set.reserve(16usize);
            hook();
        });
        assert!(growth_stats().is_none() && reveal_stats().is_none());
    }
    let mut g_stale = GrowthRunsScratch::default();
    g_stale.order_pos.reserve(8usize);
    park_scratch(g_stale, growth_epoch().wrapping_sub(1u64));
    let mut r_stale = reveals::CapRevealsScratch::default();
    r_stale.kept_set.reserve(8usize);
    reveals::park_scratch(r_stale, reveal_epoch().wrapping_sub(1u64));
    assert!(growth_stats().is_none() && reveal_stats().is_none());

    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_growth_runs_scratch(|s| {
                    s.block.push(NodeId(1u64));
                    panic!("growth unwind");
                });
            }))
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                reveals::with_cap_reveals_scratch(|s| {
                    s.gone.push(NodeId(1u64));
                    panic!("reveal unwind");
                });
            }))
            .is_err()
        );
        assert!(growth_stats().is_none() && reveal_stats().is_none());
    }
    run_thread_rest_hooks();
}

#[test]
fn tls_trim_rest_reentrancy_and_stale_epoch_lifecycle() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_tls_lifecycle)
        .join()
        .expect("fresh thread finished");
    #[cfg(target_arch = "wasm32")]
    assert_tls_lifecycle();
}
