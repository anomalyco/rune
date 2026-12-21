use std::rc::Rc;

use super::derived_tests::scope;
use super::*;
use crate::{GrowthSpec, Tracked, col, el, region};

#[test]
fn entry_cold_and_reads_stay_unallocated_for_live_leaf_memos_and_collapse_on_revive() {
    #[cfg(target_pointer_width = "64")]
    assert!(
        std::mem::size_of::<Entry>() <= 128,
        "Entry must stay <= 128 B on 64-bit, got {}",
        std::mem::size_of::<Entry>()
    );

    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("leaf", 1u32, el));
    cache = g.finish().0;
    cache.keep_since(since, 1.0);

    let leaf = &cache.entries["leaf"];
    assert!(leaf.cold.is_empty(), "live leaf memo must not allocate EntryCold");
    assert!(leaf.reads.is_empty(), "read-free leaf memo must not allocate Reads");

    // Going cold allocates EntryCold for cold_since/cold_at_s, then warm revival collapses it back.
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("other", 1u32, el));
    cache = g.finish().0;
    cache.keep_since(since, 2.0);
    assert!(!cache.entries["leaf"].cold.is_empty());
    assert_ne!(cache.entries["leaf"].cold.cold_since, 0);

    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("leaf", 1u32, el));
    cache = g.finish().0;
    cache.keep_since(since, 3.0);
    assert!(
        cache.entries["leaf"].cold.is_empty(),
        "reviving a plain leaf memo must collapse default EntryCold back to Cold::NONE"
    );
}

#[test]
fn read_keys_share_rc_str_across_nested_memo_propagation() {
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("outer", 0u32, || {
        col().child(memo("inner", 0u32, || {
            let _ = super::layout("shared-layout-key-longer-than-inline");
            el()
        }))
    }));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    let outer_key = match &cache.entries["outer"].reads.cx[0] {
        reads::Read::Layout(k, _) => k,
        _ => panic!("expected Layout read on outer"),
    };
    let inner_key = match &cache.entries["outer/inner"].reads.cx[0] {
        reads::Read::Layout(k, _) => k,
        _ => panic!("expected Layout read on inner"),
    };
    assert!(
        Rc::ptr_eq(outer_key, inner_key),
        "propagated Read::Layout key must share the same Rc<str> allocation"
    );

    // Shared Rc<str> key splits across outer + inner instead of double-charging 2x.
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let key_alloc = rc_hdr + outer_key.len();
    let vec_overhead = |r: &Reads| {
        r.cx.capacity() * std::mem::size_of::<reads::Read>()
            + r.states.capacity() * std::mem::size_of::<(u64, u64)>()
            + r.deps.capacity() * std::mem::size_of::<crate::tracked::RecordedDep>()
            + r.deferred.capacity() * std::mem::size_of::<deferred::Deferred>()
    };
    let outer_payload = reads_heap_bytes(&cache.entries["outer"].reads) - vec_overhead(&cache.entries["outer"].reads);
    let inner_payload = reads_heap_bytes(&cache.entries["outer/inner"].reads) - vec_overhead(&cache.entries["outer/inner"].reads);
    assert!(
        outer_payload + inner_payload <= key_alloc,
        "shared Rc<str> read key must not double-charge across ancestors ({} + {} <= {key_alloc})",
        outer_payload,
        inner_payload
    );
}

#[test]
fn reads_pool_bytes_drain_on_rest_and_virtual_list_rest_shrinks_row_reads() {
    let mut cache = MemoCache::default();
    let mut seed = Reads::default();
    seed.states.reserve(8);
    reads::recycle_reads(seed);
    assert!(reads::reads_pool_bytes() > 0, "recycled Reads capacity is accounted in READS_POOL");

    cache.rest();
    assert_eq!(reads::reads_pool_bytes(), 0, "MemoCache::rest() drains READS_POOL back to 0 B");

    let mut v = crate::el::virtual_list::VirtualList::default();
    v.row_reads.states.reserve(16);
    v.row_reads.states.push((1, 1));
    assert!(v.row_reads.states.capacity() > v.row_reads.states.len());
    v.rest();
    assert_eq!(
        v.row_reads.states.capacity(),
        v.row_reads.states.len(),
        "VirtualList::rest() must shrink standalone row_reads slack"
    );
}

#[test]
fn deferred_record_reuses_reads_buffers_across_row_rebuilds() {
    let inputs: Vec<Tracked<u32>> = (0..8).map(Tracked::new).collect();
    let g = scope(MemoCache::default());
    let mut list = region("list-owner", || {
        col().growth(GrowthSpec::default()).virtual_rows(
            1,
            24.0,
            |_: &Vec<Tracked<u32>>, _| "row-0".into(),
            |s: &Vec<Tracked<u32>>, _| {
                let mut sum = 0u32;
                for t in s {
                    sum = sum.wrapping_add(**t);
                }
                el().w(sum as f32)
            },
        )
    });
    list.expand_memo();
    let source = list.cold.virtual_rows.as_ref().unwrap().clone();
    let state = crate::states::StatesRef::one(&inputs);

    // First build establishes row 0's Reads buffer inside Deferred.
    source.build_row(state, 0);
    // Second rebuild reuses row 0's Reads vec buffer without allocating a fresh states Vec
    // or running shrink_to_fit on the hot path.
    source.build_row(state, 0);
    let cache = g.finish().0;
    assert_eq!(cache.entries["list-owner"].reads.deferred.len(), 1);
    assert!(cache.entries["list-owner"].reads.hold());
    Tracked::touch(&inputs[3]);
    assert!(!cache.entries["list-owner"].reads.hold());
}

#[test]
fn region_rebuilds_reuse_reads_and_rc_shells_and_trim_drains_gauge() {
    std::thread::spawn(|| {
        reads::trim_reads_pool();
        let a = Tracked::new(std::cell::Cell::new(1u32));
        let b = Tracked::new(2u32);
        let sel = crate::Selector::computed(|| 10u32);
        let mut cache = MemoCache::default();

        let build = |cache: &mut MemoCache| -> (usize, usize, usize) {
            let g = scope(std::mem::take(cache));
            drop(region("r", || {
                let sum = a.get() + *b + *sel.read();
                el().w(sum as f32)
            }));
            *cache = g.finish().0;
            let r = cache.entries["r"].reads.get().expect("region recorded reads");
            (std::ptr::from_ref(r).addr(), r.states.as_ptr().addr(), r.deps.as_ptr().addr())
        };

        let p1 = build(&mut cache);
        assert_eq!(reads::reads_pool_counts(), (0, 0));

        a.set(2);
        Tracked::touch(&a);
        let p2 = build(&mut cache);
        assert_eq!(reads::reads_pool_counts(), (1, 1));
        assert!(reads::reads_pool_bytes() > 0);
        if procwatch::gauges_enabled() {
            assert_eq!(reads::reads_pool_lease_bytes(), reads::reads_pool_bytes());
        }

        a.set(3);
        Tracked::touch(&a);
        let p3 = build(&mut cache);
        a.set(4);
        Tracked::touch(&a);
        let p4 = build(&mut cache);
        assert_eq!(p3, p1, "3rd rebuild reuses 1st entry's Rc<Reads> shell and Vec buffers");
        assert_eq!(p4, p2, "4th rebuild reuses 2nd entry's Rc<Reads> shell and Vec buffers");
        assert_eq!(cache.entries["r"].reads.states.len(), 2);
        assert_eq!(cache.entries["r"].reads.deps.len(), 1);
        assert!(cache.entries["r"].reads.hold());

        drop(cache);
        reads::trim_reads_pool();
        assert_eq!(reads::reads_pool_counts(), (0, 0));

        // Shared Cold<Reads> stays unpooled until its last owner drops.
        let mut shared_r = Reads::default();
        shared_r.states.push((1, 0));
        let c1 = crate::cold::Cold::from_owned(shared_r);
        let c2 = c1.clone();
        drop(c1);
        assert_eq!(reads::reads_pool_counts(), (0, 0));
        drop(c2);
        assert_eq!(reads::reads_pool_counts(), (1, 1));

        // Oversized inner Vec is dropped instead of parked, while its empty Rc shell is recycled.
        reads::trim_reads_pool();
        let mut big = Reads::default();
        big.states.reserve(128);
        big.states.push((7, 0));
        let big_cold = crate::cold::Cold::from_owned(big);
        let big_rc = std::ptr::from_ref(big_cold.get().unwrap()).addr();
        drop(big_cold);
        assert_eq!(reads::reads_pool_counts(), (0, 1));
        assert_eq!(reads::take_pooled_reads().states.capacity(), 0);
        let mut reused = crate::cold::Cold::<Reads>::NONE;
        {
            let slot: &mut Reads = &mut reused;
            assert!(slot.is_empty());
            assert_eq!(slot.states.capacity(), 0);
        }
        assert_eq!(std::ptr::from_ref(reused.get().unwrap()).addr(), big_rc);
        drop(reused);

        // Both buffers and Rc shells stay capped at MAX_POOLED_READS (8).
        reads::trim_reads_pool();
        let mut batch = Vec::new();
        for i in 0..16u64 {
            let mut r = Reads::default();
            r.states.push((i, 0));
            batch.push(crate::cold::Cold::from_owned(r));
        }
        drop(batch);
        assert_eq!(reads::reads_pool_counts(), (8, 8));
        if procwatch::gauges_enabled() {
            assert_eq!(reads::reads_pool_lease_bytes(), reads::reads_pool_bytes());
        }

        reads::trim_reads_pool();
        assert_eq!(reads::reads_pool_counts(), (0, 0));
        assert_eq!(reads::reads_pool_bytes(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(reads::reads_pool_lease_bytes(), 0);
        }
    })
    .join()
    .expect("region reads reuse test panicked");
}

#[test]
fn seed_built_rc_addrs_walks_only_requested_named_and_digest_entries() {
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("target", 1u32, || {
        col()
            .on_press(|_: &mut ()| {})
            .child(memo("nested", 1u32, || el().on_press(|_: &mut ()| {})))
    }));
    drop(memo("second", 1u32, || el().on_press(|_: &mut ()| {})));
    drop(cached((0x11, 0x22), || el().on_press(|_: &mut ()| {})));
    drop(memo("unrelated", 1u32, || el().on_press(|_: &mut ()| {})));
    cache = g.finish().0;
    cache.keep_since(since, 1.0);

    let target = &cache.entries["target"];
    let nested = &cache.entries["target/nested"];
    let second = &cache.entries["second"];
    let unrelated = &cache.entries["unrelated"];
    let digest = cache.digest_entries.values().next().expect("digest entry");

    let addr = |entry: &Entry| std::ptr::from_ref(entry.built.root.handlers.get().unwrap()).addr();
    let mut ids = rune_core::HashSet::default();
    let mut seen = rune_core::HashSet::default();
    cache.seed_built_rc_addrs(&ids, &mut seen);
    assert!(seen.is_empty(), "empty id set must seed nothing");

    ids.insert(target.built.id);
    ids.insert(second.built.id);
    ids.insert(digest.built.id);
    ids.insert(u64::MAX);
    cache.seed_built_rc_addrs(&ids, &mut seen);
    assert!(seen.contains(&addr(target)), "target entry must be seeded");
    assert!(seen.contains(&addr(nested)), "nested entry must be seeded");
    assert!(seen.contains(&addr(second)), "second requested entry must be seeded");
    assert!(seen.contains(&addr(digest)), "digest entry must be seeded");
    assert!(!seen.contains(&addr(unrelated)), "unrelated entry must not be walked or seeded");
}

#[test]
fn memo_accounts_and_seeds_a11y_more_rc_addrs() {
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("plain", 1u32, || el().label_static("row")));
    drop(memo("indexed", 1u32, || {
        el().label_static("row").position_in_set(1, 5)
    }));
    drop(memo("full", 1u32, || {
        el().label_static("row").description_static("details")
    }));
    cache = g.finish().0;
    cache.keep_since(since, 1.0);

    let plain = &cache.entries["plain"];
    let indexed = &cache.entries["indexed"];
    let full = &cache.entries["full"];
    let idx_bytes = indexed.built.root.cold.a11y.heap_bytes();
    let full_bytes = full.built.root.cold.a11y.heap_bytes();
    assert!(idx_bytes > 0 && idx_bytes <= 64);
    assert!(full_bytes > std::mem::size_of::<crate::el::A11yMore>());
    assert_eq!(indexed.built.own_bytes - plain.built.own_bytes, idx_bytes);
    assert_eq!(full.built.own_bytes - plain.built.own_bytes, full_bytes);

    let idx_addr = indexed.built.root.cold.a11y.more.as_ref().unwrap();
    let idx_addr = idx_addr.rc_addr();
    let full_addr = full.built.root.cold.a11y.more.as_ref().unwrap().rc_addr();
    let mut seen = rune_core::HashSet::default();
    cache.seed_owned_rc_addrs(&mut seen);
    assert!(seen.contains(&idx_addr));
    assert!(seen.contains(&full_addr));
}
