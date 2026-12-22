//! Unit tests for `InlineBoxLookup`, piece-span culling, and pooled flat-CSR
//! `HighlightReadsScratch` (collision safety, ordering, and TLS trim/rest/epoch/unwind lifecycle).

#![forbid(unsafe_code)]

use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use super::super::highlights::{InlineBoxLookup, inline_box_piece_disjoint};
use super::{
    ACTIVE_TRIM_CAP, HIGHLIGHT_READS_REST_EPOCH, HIGHLIGHT_READS_SCRATCH, HighlightReadsScratch,
    MAX_RETAINED_CAP, TailEntry, highlight_reads_pool, with_highlight_reads_scratch,
};
use crate::runtime::commit::apply::unkeyed::PooledScratch;
use crate::text::INLINE_BOX;

const SPAN_TAG: u64 = 1u64 << 61u32;
const PILL_TAG: u64 = 1u64 << 62u32;

fn assert_static<T: 'static>() {}

fn run_on_fresh_thread(f: fn()) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(f).join().expect("fresh thread finished");
    #[cfg(target_arch = "wasm32")]
    f();
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13u32; x ^= x >> 7u32; x ^= x << 17u32;
    *state = x;
    x
}

fn ref_find(metas: &[(u64, usize)], target: u64, mask: u64) -> Option<usize> {
    if mask != 0u64 && (target & mask) == 0u64 { return None; }
    metas.iter().position(|m| m.0 == target)
}

fn scratch_stats() -> Option<[(usize, usize); 5]> {
    HIGHLIGHT_READS_SCRATCH
        .try_with(|c| {
            let slot = c.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.tail_entries.len(), s.tail_entries.capacity()),
                (s.tail_buckets.len(), s.tail_buckets.capacity()),
                (s.node_hits.len(), s.node_hits.capacity()),
                (s.matched_queries.len(), s.matched_queries.capacity()),
                (s.candidates.len(), s.candidates.capacity()),
            ])
        })
        .ok()
        .flatten()
}

fn scratch_epoch() -> u64 { HIGHLIGHT_READS_REST_EPOCH.try_with(Cell::get).unwrap_or(0u64) }

fn seed_scratch(s: &mut HighlightReadsScratch, vec_cap: usize, map_cap: usize) {
    s.tail_entries.reserve(vec_cap);
    s.tail_buckets.reserve(map_cap);
    s.node_hits.reserve(vec_cap);
    s.matched_queries.reserve(vec_cap);
    s.candidates.reserve(vec_cap);
    s.tail_entries.push(TailEntry { hash: 1u64, q_idx: 0usize, tail_start: 0usize });
    s.tail_buckets.insert(1u64, (0usize, 1usize));
    s.node_hits.push((0usize, 0usize, 1usize));
    s.matched_queries.push(0usize);
    s.candidates.push(0usize);
}

#[test]
fn scratch_and_lookup_are_static_with_siphash_buckets() {
    assert_static::<HighlightReadsScratch>();
    assert_static::<InlineBoxLookup>();
    let sc = HighlightReadsScratch::default();
    let _hasher: &std::collections::hash_map::RandomState = sc.tail_buckets.hasher();
    assert!(!sc.has_capacity());
}

#[test]
fn inline_box_piece_disjoint_boundaries() {
    // Whole pieces (including ColumnSlice 0..0 inline-box-only pieces) are never skipped.
    assert!(!inline_box_piece_disjoint(true, 0usize, 0usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(true, 0usize, 4usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(true, 20usize, 30usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(true, 0usize, usize::MAX, 5usize, 10usize));

    // Non-whole pieces span inclusive start..=end against half-open a..b.
    assert!(inline_box_piece_disjoint(false, 0usize, 4usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(false, 0usize, 5usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(false, 5usize, 9usize, 5usize, 10usize));
    assert!(!inline_box_piece_disjoint(false, 9usize, 15usize, 5usize, 10usize));
    assert!(inline_box_piece_disjoint(false, 10usize, 15usize, 5usize, 10usize));
    assert!(inline_box_piece_disjoint(false, 12usize, 20usize, 5usize, 10usize));
}

#[test]
fn inline_box_lookup_fast_paths_duplicates_rtl_and_reset() {
    let mut lookup = InlineBoxLookup::default();
    let empty: Vec<(u64, usize)> = Vec::new();
    assert_eq!(lookup.find(&empty, INLINE_BOX, INLINE_BOX, |m| m.0), None);
    assert!(lookup.map.is_none());

    // <= 8 entries: linear scan, zero map allocation even when descending/duplicated.
    let small: Vec<(u64, usize)> = [3u64, 1u64, 3u64, 0u64, 2u64, 1u64, 4u64, 4u64]
        .iter()
        .enumerate()
        .map(|(i, &k)| (INLINE_BOX | k, i * 3usize))
        .collect();
    for q in [4u64, 3u64, 1u64, 0u64, 2u64, 9u64] {
        let target = INLINE_BOX | q;
        assert_eq!(lookup.find(&small, target, INLINE_BOX, |m| m.0), ref_find(&small, target, INLINE_BOX));
    }
    assert!(lookup.map.is_none());

    // > 8 entries: ascending INLINE_BOX interleaved with higher-bit PILL/SPAN tags stays zero-alloc.
    let mut interleaved = vec![(PILL_TAG | 99u64, 0usize), (SPAN_TAG | 50u64, 1usize)];
    for i in 0u64..12u64 {
        interleaved.push((INLINE_BOX | (i * 2u64), (i as usize) + 2usize));
        if i % 3u64 == 0u64 {
            interleaved.push((SPAN_TAG | i, (i as usize) + 20usize));
        }
    }
    interleaved.push((PILL_TAG | 123u64, 99usize));
    for i in [0u64, 2u64, 6u64, 10u64, 22u64, 30u64, 40u64] {
        let target = INLINE_BOX | i;
        assert_eq!(
            lookup.find(&interleaved, target, INLINE_BOX, |m| m.0),
            ref_find(&interleaved, target, INLINE_BOX),
        );
    }
    assert_eq!(lookup.find(&interleaved, PILL_TAG | 99u64, INLINE_BOX, |m| m.0), None);
    assert!(lookup.map.is_none(), "ascending and past-end misses must not allocate index map");

    // RTL / descending lookup triggers lazy map and still returns exact first matches.
    for i in (0u64..12u64).rev() {
        let target = INLINE_BOX | (i * 2u64);
        assert_eq!(lookup.find(&interleaved, target, INLINE_BOX, |m| m.0), ref_find(&interleaved, target, INLINE_BOX));
    }
    assert!(lookup.map.is_some());

    // Duplicate IDs (adjacent, separated, repeated queries, 0 and u64::MAX with mask = 0).
    let mut dup_lookup = InlineBoxLookup::default();
    let dups: Vec<(u64, usize)> = [0u64, 5u64, 5u64, 9u64, 12u64, 5u64, u64::MAX, 0u64, 9u64, u64::MAX]
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();
    for target in [0u64, 5u64, 5u64, 9u64, 1u64, u64::MAX, u64::MAX, 0u64, 77u64] {
        assert_eq!(dup_lookup.find(&dups, target, 0u64, |m| m.0), ref_find(&dups, target, 0u64));
    }

    // Resetting after map build serves a brand-new ascending slice with exact parity.
    lookup.reset();
    let fresh: Vec<(u64, usize)> = (0u64..16u64).map(|i| (INLINE_BOX | (100u64 + i), i as usize)).collect();
    for i in 0u64..16u64 {
        assert_eq!(lookup.find(&fresh, INLINE_BOX | (100u64 + i), INLINE_BOX, |m| m.0), Some(i as usize));
    }
    assert!(lookup.map.as_ref().is_some_and(rune_core::fx::FxHashMap::is_empty));
    assert_eq!(lookup.find(&fresh, INLINE_BOX | 2u64, INLINE_BOX, |m| m.0), None);
}

#[test]
fn inline_box_lookup_randomized_parity() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut lookup = InlineBoxLookup::default();
    for case in 0usize..256usize {
        lookup.reset();
        let len = (xorshift64(&mut seed) % 24u64) as usize;
        let mask = if case % 2usize == 0usize { INLINE_BOX } else { 0u64 };
        let metas: Vec<(u64, usize)> = (0usize..len)
            .map(|i| {
                let r = xorshift64(&mut seed);
                let id = if mask != 0u64 && r % 5u64 == 0u64 {
                    SPAN_TAG | (r % 12u64)
                } else {
                    mask | (r % 10u64)
                };
                (id, i)
            })
            .collect();
        for _ in 0usize..32usize {
            let r = xorshift64(&mut seed);
            let target = if mask != 0u64 && r % 7u64 == 0u64 {
                PILL_TAG | (r % 12u64)
            } else {
                mask | (r % 13u64)
            };
            assert_eq!(
                lookup.find(&metas, target, mask, |m| m.0),
                ref_find(&metas, target, mask),
                "case={case} len={len} target={target:#x}",
            );
        }
    }
}

#[test]
fn tail_csr_ordering_duplicates_unicode_and_forced_collisions() {
    let mut sc = HighlightReadsScratch::default();
    let keys: Vec<String> = [
        "m0", "row-1/m0", "row-2/m0", "root/row-1/m0", "m0", "m1", "", "foo/", "row-1/a/b", "α/β", "β",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    sc.populate_tails(&keys);

    let hit = |sc: &mut HighlightReadsScratch, hkey: &str, path: &str| -> Vec<usize> {
        sc.clear_node();
        let h = sc.hash_tail(hkey);
        sc.push_node_hit(0usize, hkey, h, path, &keys);
        sc.matched_queries.clone()
    };
    assert_eq!(hit(&mut sc, "m0", "root/#0/row-1").as_slice(), [0usize, 1usize, 3usize, 4usize].as_slice());
    assert_eq!(hit(&mut sc, "m0", "root/row-1/body").as_slice(), [0usize, 4usize].as_slice());
    assert_eq!(hit(&mut sc, "a/b", "root/#0/row-1").as_slice(), [8usize].as_slice());
    assert!(hit(&mut sc, "", "root/row-1").is_empty());
    assert_eq!(hit(&mut sc, "", "root/foo").as_slice(), [7usize].as_slice());
    assert_eq!(hit(&mut sc, "β", "α").as_slice(), [9usize, 10usize].as_slice());
    assert!(hit(&mut sc, "missing", "root/row-1").is_empty());

    // Forced hash collision: every tail across every key (and multiple tails of the same key)
    // lands in the same bucket, inserted out of order to prove sorting and exact byte checks.
    let col_keys: Vec<String> = ["row-1/alpha", "row-1/beta", "alpha", "row-1/gamma", "beta"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    sc.clear();
    let forced = 0xCAFE_BABEu64;
    for q_idx in [4usize, 2usize, 0usize, 3usize, 1usize] {
        let sel = col_keys[q_idx].as_str();
        sc.tail_entries.push(TailEntry { hash: forced, q_idx, tail_start: 0usize });
        for (at, _) in sel.match_indices('/') {
            sc.tail_entries.push(TailEntry { hash: forced, q_idx, tail_start: at + 1usize });
        }
    }
    let total = sc.tail_entries.len();
    sc.finish_tail_buckets();
    assert_eq!(sc.tail_buckets.len(), 1usize);
    assert_eq!(sc.tail_buckets.get(&forced).copied(), Some((0usize, total)));

    let path = "root/row-1";
    sc.push_node_hit(10usize, "alpha", forced, path, &col_keys);
    sc.push_node_hit(11usize, "beta", forced, path, &col_keys);
    sc.push_node_hit(12usize, "row-1/gamma", forced, path, &col_keys);
    sc.push_node_hit(13usize, "delta", forced, path, &col_keys);
    sc.push_node_hit(14usize, "alpha", forced ^ 1u64, path, &col_keys);
    assert_eq!(
        sc.node_hits.as_slice(),
        [(10usize, 0usize, 2usize), (11usize, 2usize, 2usize), (12usize, 4usize, 1usize)].as_slice(),
    );
    assert_eq!(sc.matched_queries.as_slice(), [0usize, 2usize, 1usize, 4usize, 3usize].as_slice());
    sc.clear_node();
    assert!(sc.node_hits.is_empty() && sc.matched_queries.is_empty());
    assert!(!sc.tail_buckets.is_empty() && !sc.tail_entries.is_empty());

    // Re-populating replaces previous query index without keeping stale entries.
    let next_keys = vec!["only".to_owned()];
    sc.populate_tails(&next_keys);
    let h_only = sc.hash_tail("only");
    sc.push_node_hit(0usize, "only", h_only, "root", &next_keys);
    let h_old = sc.hash_tail("alpha");
    sc.push_node_hit(1usize, "alpha", h_old, "root", &next_keys);
    assert_eq!(sc.node_hits.as_slice(), [(0usize, 0usize, 1usize)].as_slice());
    assert_eq!(sc.matched_queries.as_slice(), [0usize].as_slice());
}

fn assert_tls_lifecycle() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    // Cold untouched checkout leaves the TLS slot empty.
    with_highlight_reads_scratch(|s| assert!(!s.has_capacity()));
    assert!(scratch_stats().is_none());

    // Warm checkout caps oversized buffers to MAX_RETAINED_CAP / hash_usable_cap(MAX_RETAINED_CAP).
    let max_hash = hash_usable_cap(MAX_RETAINED_CAP);
    let trim_hash = hash_usable_cap(ACTIVE_TRIM_CAP);
    with_highlight_reads_scratch(|s| seed_scratch(s, MAX_RETAINED_CAP + 128usize, max_hash + 64usize));
    let warm = scratch_stats().expect("scratch parked after warm checkout");
    assert_eq!(warm.map(|(l, _)| l), [0usize; 5]);
    for i in [0usize, 2usize, 3usize, 4usize] {
        assert!(warm[i].1 > ACTIVE_TRIM_CAP && warm[i].1 <= MAX_RETAINED_CAP, "vec {i} cap={}", warm[i].1);
    }
    assert!(warm[1].1 > trim_hash && warm[1].1 <= max_hash, "map cap={}", warm[1].1);

    // Active trim shrinks to ACTIVE_TRIM_CAP / hash_usable_cap(ACTIVE_TRIM_CAP) and is idempotent.
    let e0 = scratch_epoch();
    run_thread_trim_hooks();
    assert_eq!(scratch_epoch(), e0.wrapping_add(1u64));
    let trimmed = scratch_stats().expect("scratch retained after trim");
    for i in [0usize, 2usize, 3usize, 4usize] {
        assert!(trimmed[i].1 > 0usize && trimmed[i].1 <= ACTIVE_TRIM_CAP, "vec {i} cap={}", trimmed[i].1);
    }
    assert!(trimmed[1].1 > 0usize && trimmed[1].1 <= trim_hash, "map cap={}", trimmed[1].1);
    run_thread_trim_hooks();
    assert_eq!(scratch_stats(), Some(trimmed));

    // Re-entrant checkout yields an isolated fresh scratch.
    with_highlight_reads_scratch(|outer| {
        outer.candidates.push(1usize);
        with_highlight_reads_scratch(|inner| {
            assert!(inner.candidates.is_empty());
            inner.candidates.push(2usize);
        });
        assert_eq!(outer.candidates.as_slice(), [1usize].as_slice());
    });

    // Active RefCell borrow contention falls back cleanly without panicking.
    HIGHLIGHT_READS_SCRATCH
        .try_with(|c| {
            let _held = c.try_borrow_mut().expect("hold TLS borrow");
            with_highlight_reads_scratch(|s| {
                s.candidates.push(9usize);
                assert_eq!(s.candidates.as_slice(), [9usize].as_slice());
            });
            run_thread_trim_hooks();
            run_thread_rest_hooks();
        })
        .expect("TLS accessible");

    // Rest hook drops the parked scratch to 0 B (None).
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    // Trim or rest while checked out invalidates the guard epoch and discards on drop.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_highlight_reads_scratch(|s| { s.candidates.reserve(16usize); hook(); });
        assert!(scratch_stats().is_none());
    }
    let mut stale = HighlightReadsScratch::default();
    stale.candidates.reserve(16usize);
    highlight_reads_pool().park(stale, scratch_epoch().wrapping_sub(1u64));
    assert!(scratch_stats().is_none());

    // Unwind discards checked-out scratch instead of parking potentially dirty state.
    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        run_thread_rest_hooks();
        let res = catch_unwind(AssertUnwindSafe(|| {
            with_highlight_reads_scratch(|s| { s.tail_entries.reserve(16usize); s.tail_buckets.reserve(16usize); panic!("unwind"); });
        }));
        assert!(res.is_err());
        assert!(scratch_stats().is_none());
    }

    run_thread_rest_hooks();
}

#[test]
fn highlight_reads_scratch_tls_lifecycle() { run_on_fresh_thread(assert_tls_lifecycle); }
