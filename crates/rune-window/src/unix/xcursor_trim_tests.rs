//! Unit tests for `BoundedXCursorCache` LRU recency tracking, `trim_to` / `clear` capacity
//! reclamation, overwrite byte accounting, and process-global trim/rest hook registration.

use std::sync::Arc;

use rune_core::hash_usable_cap;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use crate::cursor::CursorIcon;

use super::{
    BoundedXCursorCache, CACHE, MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, TRIM_CACHE_BYTES,
    TRIM_CACHE_ENTRIES, XCursorImage, cache,
};

fn make_image(bytes: usize, fill: u8) -> Arc<XCursorImage> {
    Arc::new(XCursorImage {
        width: 1,
        height: 1,
        xhot: 0,
        yhot: 0,
        argb: vec![fill; bytes],
    })
}

#[test]
fn lru_get_refreshes_recency_so_oldest_accessed_is_evicted() {
    let mut c = BoundedXCursorCache::new(3, 1024);
    let a = make_image(16, 1);
    let b = make_image(16, 2);
    let c_img = make_image(16, 3);
    let d = make_image(16, 4);

    assert!(c.insert((CursorIcon::Default, 24), Some(Arc::clone(&a))).is_empty());
    assert!(c.insert((CursorIcon::Pointer, 24), Some(Arc::clone(&b))).is_empty());
    assert!(c.insert((CursorIcon::Text, 24), Some(Arc::clone(&c_img))).is_empty());
    assert_eq!((c.len(), c.total_bytes()), (3, 48));

    // Refresh `Default` so `Pointer` becomes least-recently used.
    assert!(c.get(&(CursorIcon::Default, 24)).is_some());
    assert!(c.get(&(CursorIcon::Wait, 24)).is_none());

    let evicted = c.insert((CursorIcon::Move, 24), Some(Arc::clone(&d)));
    assert_eq!(evicted.len(), 1);
    assert!(Arc::ptr_eq(&evicted[0], &b));
    assert_eq!((c.len(), c.total_bytes()), (3, 48));
    assert!(c.get(&(CursorIcon::Pointer, 24)).is_none());
    assert!(c.get(&(CursorIcon::Default, 24)).is_some());
    assert!(c.get(&(CursorIcon::Text, 24)).is_some());
    assert!(c.get(&(CursorIcon::Move, 24)).is_some());
}

#[test]
fn trim_to_enforces_entry_and_byte_caps_keeping_most_recent() {
    let mut c = BoundedXCursorCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES);
    let mut imgs = Vec::new();
    for i in 0..24u32 {
        let img = make_image(32, i as u8);
        c.insert((CursorIcon::Default, i), Some(Arc::clone(&img)));
        imgs.push(img);
    }
    assert_eq!((c.len(), c.total_bytes()), (24, 24 * 32));
    assert!(c.capacity() > hash_usable_cap(TRIM_CACHE_ENTRIES));

    // Promote the two oldest entries so they survive alongside the six newest (18..24).
    assert!(c.get(&(CursorIcon::Default, 0)).is_some());
    assert!(c.get(&(CursorIcon::Default, 1)).is_some());

    let evicted = c.trim_to(TRIM_CACHE_BYTES, TRIM_CACHE_ENTRIES);
    assert_eq!(evicted.len(), 16);
    assert_eq!((c.len(), c.total_bytes()), (8, 8 * 32));
    assert!(c.capacity() <= hash_usable_cap(8));
    // Bitmaps stay alive until caller drops `evicted` outside any lock.
    assert_eq!(Arc::strong_count(&imgs[2]), 2);
    drop(evicted);
    for i in 2..18usize {
        assert_eq!(Arc::strong_count(&imgs[i]), 1, "entry {i} should be evicted");
    }
    for i in [0, 1, 18, 19, 20, 21, 22, 23] {
        assert_eq!(Arc::strong_count(&imgs[i]), 2, "entry {i} should remain");
    }

    // Repeating `trim_to` with the same cap is a no-op with stable capacity.
    let cap_after_trim = c.capacity();
    assert!(c.trim_to(TRIM_CACHE_BYTES, TRIM_CACHE_ENTRIES).is_empty());
    assert_eq!(c.capacity(), cap_after_trim);

    // Byte cap tighter than entry cap: 70 bytes keeps only the 2 most-recent 32-byte entries.
    let byte_evicted = c.trim_to(70, 64);
    assert_eq!(byte_evicted.len(), 6);
    drop(byte_evicted);
    assert_eq!((c.len(), c.total_bytes()), (2, 64));
    assert_eq!(Arc::strong_count(&imgs[0]), 2);
    assert_eq!(Arc::strong_count(&imgs[1]), 2);

    // Zero byte cap evicts decoded bitmaps while allowing a 0-byte negative entry.
    c.insert((CursorIcon::Pointer, 99), None);
    let zero_byte_evicted = c.trim_to(0, 64);
    assert_eq!(zero_byte_evicted.len(), 2);
    drop(zero_byte_evicted);
    assert_eq!((c.len(), c.total_bytes()), (1, 0));
    assert!(matches!(c.get(&(CursorIcon::Pointer, 99)), Some(None)));

    // Zero entry cap clears even negative entries and releases map capacity.
    assert!(c.trim_to(usize::MAX, 0).is_empty());
    assert_eq!((c.len(), c.total_bytes(), c.capacity()), (0, 0, 0));
}

#[test]
fn clear_resets_len_bytes_and_capacity_to_zero() {
    let mut c = BoundedXCursorCache::new(64, 65_536);
    let mut imgs = Vec::new();
    for i in 0..32u32 {
        let img = make_image(64, i as u8);
        c.insert((CursorIcon::Default, i), Some(Arc::clone(&img)));
        imgs.push(img);
    }
    assert_eq!((c.len(), c.total_bytes()), (32, 32 * 64));
    assert!(c.capacity() >= 32);

    let dropped = c.clear();
    assert_eq!((c.len(), c.total_bytes(), c.capacity()), (0, 0, 0));
    assert_eq!(dropped.len(), 32);
    assert_eq!(Arc::strong_count(&imgs[0]), 2);
    drop(dropped);
    for img in &imgs {
        assert_eq!(Arc::strong_count(img), 1);
    }

    // Second clear on an already-empty cache stays empty with zero capacity.
    assert!(c.clear().is_empty());
    assert_eq!((c.len(), c.total_bytes(), c.capacity()), (0, 0, 0));
}

#[test]
fn reinsert_existing_key_updates_bytes_and_recency_without_drift() {
    let mut c = BoundedXCursorCache::new(4, 100);
    let a1 = make_image(20, 1);
    let b = make_image(50, 2);
    let a2 = make_image(60, 3);
    let a3 = make_image(10, 4);
    let a4 = make_image(30, 5);
    let huge = make_image(120, 6);

    c.insert((CursorIcon::Default, 24), Some(Arc::clone(&a1)));
    c.insert((CursorIcon::Pointer, 24), Some(Arc::clone(&b)));
    assert_eq!((c.len(), c.total_bytes()), (2, 70));

    // Growing `Default` from 20 to 60 exceeds 100 alongside `Pointer` (50), evicting `Pointer`.
    let evicted = c.insert((CursorIcon::Default, 24), Some(Arc::clone(&a2)));
    assert_eq!(evicted.len(), 2);
    drop(evicted);
    assert_eq!(Arc::strong_count(&a1), 1);
    assert_eq!(Arc::strong_count(&b), 1);
    assert_eq!((c.len(), c.total_bytes()), (1, 60));

    // Shrinking `Default` from 60 to 10 subtracts the delta cleanly.
    let replaced = c.insert((CursorIcon::Default, 24), Some(Arc::clone(&a3)));
    assert_eq!(replaced.len(), 1);
    assert!(Arc::ptr_eq(&replaced[0], &a2));
    assert_eq!((c.len(), c.total_bytes()), (1, 10));

    // Replacing a bitmap with `None` and back preserves exact byte totals.
    let neg_replaced = c.insert((CursorIcon::Default, 24), None);
    assert_eq!(neg_replaced.len(), 1);
    assert!(Arc::ptr_eq(&neg_replaced[0], &a3));
    assert_eq!((c.len(), c.total_bytes()), (1, 0));

    c.insert((CursorIcon::Default, 24), Some(Arc::clone(&a4)));
    assert_eq!((c.len(), c.total_bytes()), (1, 30));

    // Oversized insert leaves existing entries and tracked bytes unchanged.
    assert!(c.insert((CursorIcon::Default, 24), Some(Arc::clone(&huge))).is_empty());
    assert_eq!((c.len(), c.total_bytes()), (1, 30));

    // Re-inserting refreshes recency so `Default` outlives `Text` when filling to capacity.
    c.insert((CursorIcon::Text, 24), Some(make_image(10, 7)));
    c.insert((CursorIcon::Default, 24), Some(make_image(10, 8)));
    c.insert((CursorIcon::Move, 24), Some(make_image(10, 9)));
    c.insert((CursorIcon::Wait, 24), Some(make_image(10, 10)));
    c.insert((CursorIcon::Grab, 24), Some(make_image(10, 11)));
    assert_eq!((c.len(), c.total_bytes()), (4, 40));
    assert!(c.get(&(CursorIcon::Text, 24)).is_none());
    assert!(c.get(&(CursorIcon::Default, 24)).is_some());
}

#[test]
fn global_cache_hooks_trim_and_clear_on_rest() {
    assert_eq!(MAX_CACHE_ENTRIES, 64);
    assert_eq!(MAX_CACHE_BYTES, 16 * 1024 * 1024);
    assert_eq!(TRIM_CACHE_ENTRIES, 8);
    assert_eq!(TRIM_CACHE_BYTES, 1024 * 1024);

    let global = cache();
    assert!(std::ptr::eq(global, cache()));
    assert!(CACHE.get().is_some());

    // Use high synthetic sizes disjoint from real cursor lookups so parallel tests cannot collide.
    let mut small = Vec::new();
    let evicted_setup = {
        let mut guard = global.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for i in 0..16u32 {
            let img = make_image(64, i as u8);
            out.extend(guard.insert((CursorIcon::Default, u32::MAX - i), Some(Arc::clone(&img))));
            small.push(img);
        }
        out
    };
    drop(evicted_setup);

    run_thread_trim_hooks();
    let retained_small = small.iter().filter(|img| Arc::strong_count(img) > 1).count();
    assert!(retained_small <= TRIM_CACHE_ENTRIES);
    for img in &small[..8] {
        assert_eq!(Arc::strong_count(img), 1);
    }

    run_thread_rest_hooks();
    for img in &small {
        assert_eq!(Arc::strong_count(img), 1);
    }

    // Verify the 1 MiB byte cap on global soft trim using four 512 KiB synthetic bitmaps.
    let mut large = Vec::new();
    let evicted_large_setup = {
        let mut guard = global.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for i in 0..4u32 {
            let img = make_image(512 * 1024, i as u8);
            out.extend(
                guard.insert((CursorIcon::Default, u32::MAX - 100 - i), Some(Arc::clone(&img))),
            );
            large.push(img);
        }
        out
    };
    drop(evicted_large_setup);

    run_thread_trim_hooks();
    let retained_large = large.iter().filter(|img| Arc::strong_count(img) > 1).count();
    assert!(retained_large <= 2);
    assert_eq!(Arc::strong_count(&large[0]), 1);
    assert_eq!(Arc::strong_count(&large[1]), 1);

    run_thread_rest_hooks();
    for img in &large {
        assert_eq!(Arc::strong_count(img), 1);
    }
}
