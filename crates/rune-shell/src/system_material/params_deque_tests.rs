use super::{BoundedMaskCache, FadeMaskKey, MAX_MASK_CACHE_BYTES, MAX_MASK_CACHE_ENTRIES};

fn key(left: u16) -> FadeMaskKey {
    FadeMaskKey {
        left,
        right: u16::MAX,
        top: u16::MAX,
        bottom: u16::MAX,
    }
}

#[test]
fn fifo_entry_eviction_and_hit_do_not_promote_across_wrap() {
    let mut cache: BoundedMaskCache<usize> = BoundedMaskCache::new();
    let total = MAX_MASK_CACHE_ENTRIES * 3;
    for i in 0..total {
        let got = cache
            .get_or_insert_with(key(i as u16), |_| Some((4096, i)))
            .copied();
        assert_eq!(got, Some(i));
    }
    let oldest = total - MAX_MASK_CACHE_ENTRIES;
    assert_eq!(cache.len(), MAX_MASK_CACHE_ENTRIES);
    assert_eq!(cache.total_bytes(), MAX_MASK_CACHE_ENTRIES * 4096);
    for i in 0..oldest {
        assert!(!cache.contains(key(i as u16)));
    }
    for i in oldest..total {
        assert!(cache.contains(key(i as u16)));
    }

    // Hitting the oldest entry returns it without rebuilding or refreshing its FIFO position.
    let mut rebuilt = false;
    let hit = cache
        .get_or_insert_with(key(oldest as u16), |_| {
            rebuilt = true;
            Some((4096, usize::MAX))
        })
        .copied();
    assert_eq!(hit, Some(oldest));
    assert!(!rebuilt);

    let next = total;
    assert_eq!(
        cache
            .get_or_insert_with(key(next as u16), |_| Some((4096, next)))
            .copied(),
        Some(next)
    );
    assert!(!cache.contains(key(oldest as u16)));
    assert!(cache.contains(key((oldest + 1) as u16)));
    assert!(cache.contains(key(next as u16)));
    assert_eq!(cache.len(), MAX_MASK_CACHE_ENTRIES);
}

#[test]
fn byte_cap_oversized_entry_and_failed_build_preserve_accounting() {
    let mut cache: BoundedMaskCache<usize> = BoundedMaskCache::new();
    for i in 0..MAX_MASK_CACHE_ENTRIES {
        assert_eq!(
            cache
                .get_or_insert_with(key(i as u16), |_| Some((4096, i)))
                .copied(),
            Some(i)
        );
    }

    // Returning `None` from `build` leaves existing entries and byte totals intact.
    assert_eq!(cache.get_or_insert_with(key(999), |_| None), None);
    assert_eq!(cache.len(), MAX_MASK_CACHE_ENTRIES);
    assert_eq!(cache.total_bytes(), MAX_MASK_CACHE_ENTRIES * 4096);
    assert!(cache.contains(key(0)));

    // An entry larger than `MAX_MASK_CACHE_BYTES` evicts all prior entries without looping.
    let oversized = MAX_MASK_CACHE_BYTES + 1;
    assert_eq!(
        cache
            .get_or_insert_with(key(1000), |_| Some((oversized, 77)))
            .copied(),
        Some(77)
    );
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.total_bytes(), oversized);
    assert!(!cache.contains(key((MAX_MASK_CACHE_ENTRIES - 1) as u16)));
    assert!(cache.contains(key(1000)));
}
