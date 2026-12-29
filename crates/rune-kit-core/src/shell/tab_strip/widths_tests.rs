use super::*;

#[test]
fn warm_open_get_and_record_preserve_and_update_cached_widths() {
    natural_cache().borrow_mut().0.clear();
    let probe = NaturalCacheProbe::current();
    let font = TextStyle::new(13.0, 500.0);
    let epoch = CacheEpoch::new(1.0, false, true, font);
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
    let epoch2 = CacheEpoch::new(1.25, false, true, font);
    let next = StripNaturalCache::open("strip-warm", epoch2, &slots);
    assert_eq!(next.get("a"), None);
    next.record("a", 110.0);
    assert_eq!(next.get("a"), Some(110.0));
    assert_eq!(warm.get("a"), None);

    // Title font change invalidates cached tab widths even at the same text scale.
    let epoch3 = CacheEpoch::new(1.25, false, true, TextStyle::new(12.0, 400.0));
    let font_next = StripNaturalCache::open("strip-warm", epoch3, &slots);
    assert_eq!(font_next.get("a"), None);
    assert_eq!(next.get("a"), None);
    font_next.record("a", 104.0);
    assert_eq!(font_next.get("a"), Some(104.0));

    // Cold record after eviction re-inserts the strip entry for the handle's epoch.
    natural_cache().borrow_mut().0.remove("strip-warm");
    assert!(!probe.contains("strip-warm"));
    font_next.record("a", 120.0);
    assert!(probe.contains("strip-warm"));
    assert_eq!(font_next.get("a"), Some(120.0));
}

#[test]
fn open_evicts_at_kept_cap_and_prunes_stale_tab_ids() {
    natural_cache().borrow_mut().0.clear();
    let probe = NaturalCacheProbe::current();
    let epoch = CacheEpoch::new(1.0, false, false, TextStyle::new(13.0, 500.0));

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

#[test]
fn warm_open_shares_slot_and_rest_eviction_round_trips() {
    natural_cache().borrow_mut().0.clear();
    let probe = NaturalCacheProbe::current();
    let font = TextStyle::new(13.0, 500.0);
    let epoch = CacheEpoch::new(1.0, false, true, font);
    let epoch2 = CacheEpoch::new(1.5, false, true, font);
    let slots = [TabSlot::new("a")];

    let first = StripNaturalCache::open("strip-shared", epoch, &slots);
    first.record("a", 72.0);
    let second = StripNaturalCache::open("strip-shared", epoch, &slots);
    assert!(Rc::ptr_eq(&first.key, &second.key));
    let e1 = first.upgrade_entry().expect("first handle live");
    let e2 = second.upgrade_entry().expect("second handle live");
    assert!(Rc::ptr_eq(&e1, &e2));
    drop((e1, e2));
    assert_eq!(second.get("a"), Some(72.0));
    second.record("a", 88.0);
    assert_eq!(first.get("a"), Some(88.0));

    // Rest at commit_gen 0 drops the entry and releases the weak handle target immediately.
    rest_natural_cache(&mut natural_cache().borrow_mut(), 0);
    assert!(!probe.contains("strip-shared"));
    assert!(first.upgrade_entry().is_none());
    assert_eq!(first.get("a"), None);
    assert_eq!(second.get("a"), None);

    // Recording after eviction re-inserts the strip; peer handles reconnect on read.
    second.record("a", 95.0);
    assert!(probe.contains("strip-shared"));
    assert_eq!(second.get("a"), Some(95.0));
    assert_eq!(first.get("a"), Some(95.0));

    // Rest keeps the entry on a matching non-zero commit generation and evicts once stale.
    first.upgrade_entry().expect("reconnected").borrow_mut().last_commit = 7;
    rest_natural_cache(&mut natural_cache().borrow_mut(), 7);
    assert!(probe.contains("strip-shared"));
    let reset = StripNaturalCache::open("strip-shared", epoch2, &slots);
    assert_eq!(reset.get("a"), None);
    assert_eq!(first.get("a"), None);
    let evict_gen = reset.upgrade_entry().expect("reset live").borrow().last_commit.wrapping_add(1).max(1);
    rest_natural_cache(&mut natural_cache().borrow_mut(), evict_gen);
    assert!(!probe.contains("strip-shared"));
    assert_eq!(reset.get("a"), None);
}
