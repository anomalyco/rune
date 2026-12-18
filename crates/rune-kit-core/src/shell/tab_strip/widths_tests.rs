use super::*;

#[test]
fn warm_open_get_and_record_preserve_and_update_cached_widths() {
    natural_cache().borrow_mut().0.clear();
    let probe = NaturalCacheProbe::current();
    let epoch = CacheEpoch::new(1.0, false, true);
    let slots = [TabSlot::new("a"), TabSlot::new("b")];

    let cache = StripNaturalCache::open("strip-warm", epoch, &slots);
    assert_eq!(probe.len(), 1);
    assert!(probe.contains("strip-warm"));
    assert_eq!(cache.get("a"), None);

    // Cold insert and warm overwrite both return the latest finite positive width.
    cache.record("a", 84.5);
    assert_eq!(cache.get("a"), Some(84.5));
    cache.record("a", 96.0);
    assert_eq!(cache.get("a"), Some(96.0));

    // Non-finite writes are ignored; negative writes clamp to 0.0 and read back as None.
    cache.record("a", f32::NAN);
    cache.record("a", f32::INFINITY);
    assert_eq!(cache.get("a"), Some(96.0));
    cache.record("b", -5.0);
    assert_eq!(cache.get("b"), None);

    // Warm open on the same epoch keeps the cached entry without duplicating the strip slot.
    let warm = StripNaturalCache::open("strip-warm", epoch, &slots);
    assert_eq!(probe.len(), 1);
    assert_eq!(warm.get("a"), Some(96.0));

    // Epoch change invalidates cached tab widths; stale handles read None.
    let epoch2 = CacheEpoch::new(1.25, false, true);
    let next = StripNaturalCache::open("strip-warm", epoch2, &slots);
    assert_eq!(next.get("a"), None);
    next.record("a", 110.0);
    assert_eq!(next.get("a"), Some(110.0));
    assert_eq!(warm.get("a"), None);

    // Cold record after eviction re-inserts the strip entry for the handle's epoch.
    natural_cache().borrow_mut().0.remove("strip-warm");
    assert!(!probe.contains("strip-warm"));
    next.record("a", 120.0);
    assert!(probe.contains("strip-warm"));
    assert_eq!(next.get("a"), Some(120.0));
}

#[test]
fn open_evicts_at_kept_cap_and_prunes_stale_tab_ids() {
    natural_cache().borrow_mut().0.clear();
    let probe = NaturalCacheProbe::current();
    let epoch = CacheEpoch::new(1.0, false, false);

    for i in 0..KEPT {
        let _ = StripNaturalCache::open(&format!("s-{i}"), epoch, &[]);
    }
    assert_eq!(probe.len(), KEPT);

    // Warm hit at the cap does not evict existing strips.
    let _ = StripNaturalCache::open("s-0", epoch, &[]);
    assert_eq!(probe.len(), KEPT);

    // Cold miss past the cap clears prior strips before inserting the new one.
    let overflow = StripNaturalCache::open("s-overflow", epoch, &[]);
    assert_eq!(probe.len(), 1);
    assert!(probe.contains("s-overflow"));
    assert!(!probe.contains("s-0"));

    for i in 0..300usize {
        overflow.record(&format!("t-{i}"), 50.0 + i as f32);
    }
    let live_slots = [TabSlot::new("t-1"), TabSlot::new("t-250")];
    let pruned = StripNaturalCache::open("s-overflow", epoch, &live_slots);
    assert_eq!(pruned.get("t-1"), Some(51.0));
    assert_eq!(pruned.get("t-250"), Some(300.0));
    assert_eq!(pruned.get("t-0"), None);
    assert_eq!(pruned.get("t-299"), None);
}
