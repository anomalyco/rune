#![allow(unsafe_code)]
//! Counting-allocator regression tests proving repeated idle `LayoutStore::trim` / `trim_in_place`
//! and `LayoutStore::storage_stats` perform zero heap allocations.

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

use std::sync::Mutex;

use rune_taffy::{CompactStyle, LayoutStore};

/// Serialise thread-allocation assertions across tests sharing the process-wide counting allocator.
static SERIAL: Mutex<()> = Mutex::new(());

fn make_cold_styles(count: usize) -> Vec<CompactStyle> {
    (0..count)
        .map(|i| {
            let mut s = CompactStyle::default();
            s.set_margin_left((i + 1) as f32);
            assert!(s.heap_bytes() > 0);
            s
        })
        .collect()
}

fn mount_shared_pairs(store: &mut LayoutStore, styles: &[CompactStyle]) {
    store.begin_commit();
    for (i, st) in styles.iter().enumerate() {
        let m0 = store.begin_children();
        let _ = store.sync_node((i * 2) as u64, (i * 2) as u32, st.clone(), None, false, m0, false);
        let m1 = store.begin_children();
        let _ = store.sync_node(
            (i * 2 + 1) as u64,
            (i * 2 + 1) as u32,
            st.clone(),
            None,
            false,
            m1,
            false,
        );
    }
    store.finish_flatten();
}

#[test]
fn repeated_idle_trim_with_sparse_keys_performs_zero_allocations() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let style = CompactStyle::default();

    for k in [0usize, 1, 3, 4, 7, 8, 14, 15, 28, 29] {
        let mut store = LayoutStore::with_capacity(64);

        // Grow sparse_by_key well above `k`, then shrink the live set to `k` sparse keys.
        store.begin_commit();
        for i in 0..64u64 {
            let m = store.begin_children();
            let _ = store.sync_node(u64::MAX - i, i as u32, style.clone(), None, false, m, false);
        }
        store.finish_flatten();

        store.begin_commit();
        for i in 0..k as u64 {
            let m = store.begin_children();
            let _ = store.sync_node(u64::MAX - i, i as u32, style.clone(), None, false, m, false);
        }
        store.finish_flatten();

        store.trim_in_place(true);
        let allocs_before = procwatch::alloc::thread_allocations();
        store.trim_in_place(true);
        let allocs_after = procwatch::alloc::thread_allocations();
        assert_eq!(
            allocs_after, allocs_before,
            "second trim_in_place(true) with {k} sparse keys must allocate nothing"
        );

        store.trim(true, None, |_, _| {});
        let allocs_before_trim = procwatch::alloc::thread_allocations();
        store.trim(true, None, |_, _| {});
        let allocs_after_trim = procwatch::alloc::thread_allocations();
        assert_eq!(
            allocs_after_trim, allocs_before_trim,
            "second trim(true) with {k} sparse keys must allocate nothing"
        );
    }
}

#[test]
fn repeated_storage_stats_with_shared_cold_styles_performs_zero_allocations() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    // <= 32 distinct shared Rc<ColdStyle> pointers deduplicate on the stack with 0 allocations
    // even on the first storage_stats() call.
    let styles_small = make_cold_styles(12);
    let expected_small: usize = styles_small.iter().map(CompactStyle::heap_bytes).sum();
    let mut store = LayoutStore::new();
    mount_shared_pairs(&mut store, &styles_small);

    let allocs_before_small = procwatch::alloc::thread_allocations();
    let s1 = store.storage_stats();
    let s2 = store.storage_stats();
    let allocs_after_small = procwatch::alloc::thread_allocations();
    assert_eq!(s1.cold_style_bytes, expected_small);
    assert_eq!(s2, s1);
    assert_eq!(
        allocs_after_small, allocs_before_small,
        "storage_stats() with <= 32 shared Rc<ColdStyle> must perform zero heap allocations"
    );

    // > 32 distinct shared Rc<ColdStyle> pointers warm the reusable scratch once; repeat
    // storage_stats() and repeated idle rest (trim_in_place + storage_stats) allocate nothing.
    let styles_large = make_cold_styles(48);
    let expected_large: usize = styles_large.iter().map(CompactStyle::heap_bytes).sum();
    mount_shared_pairs(&mut store, &styles_large);

    store.trim_in_place(true);
    let l1 = store.storage_stats();
    assert_eq!(l1.cold_style_bytes, expected_large);

    let allocs_before_large = procwatch::alloc::thread_allocations();
    store.trim_in_place(true);
    let l2 = store.storage_stats();
    let allocs_after_large = procwatch::alloc::thread_allocations();
    assert_eq!(l2, l1);
    assert_eq!(
        allocs_after_large, allocs_before_large,
        "repeated trim_in_place(true) + storage_stats() with > 32 shared Rc<ColdStyle> must allocate nothing"
    );
}