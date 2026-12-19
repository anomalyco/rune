#![forbid(unsafe_code)]

use super::{DynamicIconCache, DynamicIconError, DynamicIconLimits, OwnedIcon};

const fn const_len(cache: &DynamicIconCache) -> usize {
    cache.len()
}

const fn const_is_empty(cache: &DynamicIconCache) -> bool {
    cache.is_empty()
}

fn sample_icon(name: &str, body: &str) -> OwnedIcon {
    OwnedIcon::from_parts(name, 16.0, body)
}

#[test]
fn lru_eviction_preserves_order_across_get_dedup_and_wraparound() {
    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 3,
        max_bytes: 1024 * 1024,
        shrink_min_capacity: 2,
    });
    assert_eq!(const_len(&cache), 0);
    assert!(const_is_empty(&cache));

    let a = sample_icon("a", "<path d=\"M0 0h1\"/>");
    let b = sample_icon("b", "<path d=\"M0 0h2\"/>");
    let c = sample_icon("c", "<path d=\"M0 0h3\"/>");
    let d = sample_icon("d", "<path d=\"M0 0h4\"/>");
    let e = sample_icon("e", "<path d=\"M0 0h5\"/>");
    let (a_raw, b_raw) = (a.id(), b.id());

    let id_a = cache.register_owned(a).unwrap();
    let id_b = cache.register_owned(b).unwrap();
    let id_c = cache.register_owned(c).unwrap();
    assert_eq!(const_len(&cache), 3);
    assert!(!const_is_empty(&cache));

    // Touch `a` via `get` (`[b, c, a]`), then insert `d` -> evicts `b` (`[c, a, d]`).
    assert!(cache.get(id_a).is_some());
    let mut evicted = Vec::new();
    let id_d = cache
        .register_owned_with_evict(d, &mut |raw| evicted.push(raw))
        .unwrap();
    assert_eq!(evicted, [b_raw]);
    assert_eq!(cache.evictions(), 1);
    assert!(!cache.contains(id_b));
    assert!(cache.peek(id_b).is_none());
    assert_eq!(id_d.slot(), id_b.slot());
    assert!(id_d.generation() > id_b.generation());

    // Content-identical re-registration moves oldest `c` to MRU (`[a, d, c]`), so `e` evicts `a`.
    let id_c_dup = cache
        .register_owned(sample_icon("c", "<path d=\"M0 0h3\"/>"))
        .unwrap();
    assert_eq!(id_c_dup, id_c);
    assert_eq!(cache.len(), 3);
    cache
        .register_owned_with_evict(e, &mut |raw| evicted.push(raw))
        .unwrap();
    assert_eq!(evicted, [b_raw, a_raw]);
    assert!(!cache.contains(id_a) && cache.contains(id_c));

    // Repeated inserts wrap the `VecDeque` ring buffer while keeping `len` and `evictions` exact.
    for i in 0..40u32 {
        let icon = sample_icon(&format!("wrap-{i}"), &format!("<path d=\"M0 0h{i}\"/>"));
        cache.register_owned(icon).unwrap();
        assert_eq!(cache.len(), 3);
    }
    assert_eq!(cache.evictions(), 42);
}

#[test]
fn byte_budget_limits_remove_retain_and_clear_stay_in_sync() {
    let unit = sample_icon("s", "x").approx_bytes();
    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 8,
        max_bytes: unit * 3 + 4,
        shrink_min_capacity: 2,
    });

    let i1 = sample_icon("1", "a");
    let i2 = sample_icon("2", "b");
    let i3 = sample_icon("3", "c");
    let i4 = sample_icon("4", "d");
    let (r1, r2, r3, r4) = (i1.id(), i2.id(), i3.id(), i4.id());
    let id1 = cache.register_owned(i1).unwrap();
    let id2 = cache.register_owned(i2).unwrap();
    let id3 = cache.register_owned(i3).unwrap();
    assert_eq!(cache.bytes(), unit * 3);

    let mut evicted = Vec::new();
    let id4 = cache
        .register_owned_with_evict(i4, &mut |raw| evicted.push(raw))
        .unwrap();
    assert_eq!(evicted, [r1]);
    assert!(!cache.contains(id1));
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.bytes(), unit * 3);

    // `retain_with_evict` drops non-matching entries in front-to-back order.
    let mut retained_out = Vec::new();
    cache.retain_with_evict(|id, _| id == id3, &mut |raw| retained_out.push(raw));
    assert_eq!(retained_out, [r2, r4]);
    assert!(!cache.contains(id2) && !cache.contains(id4));
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.bytes(), unit);

    let i5 = sample_icon("5", "e");
    let r5 = i5.id();
    let _id5 = cache.register_owned(i5).unwrap();
    let mut shrunk = Vec::new();
    cache.set_limits_with_evict(
        DynamicIconLimits {
            max_entries: 1,
            max_bytes: unit * 2,
            shrink_min_capacity: 1,
        },
        &mut |raw| shrunk.push(raw),
    );
    assert_eq!(shrunk, [r3]);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.bytes(), unit);

    let mut cleared = Vec::new();
    cache.clear_with_evict(&mut |raw| cleared.push(raw));
    assert_eq!(cleared, [r5]);
    assert!(const_is_empty(&cache));
    assert_eq!(cache.bytes(), 0);

    assert!(matches!(
        cache.register_owned(sample_icon("big", &"z".repeat(unit * 4))),
        Err(DynamicIconError::ExceedsByteBudget { .. })
    ));
    let id_only = cache.register_owned(sample_icon("k", "k")).unwrap();
    assert!(cache.remove(id_only).is_some());
    assert!(cache.remove(id_only).is_none());
    assert_eq!(cache.len(), 0);

    cache.set_limits(DynamicIconLimits {
        max_entries: 0,
        max_bytes: 0,
        shrink_min_capacity: 0,
    });
    assert_eq!(
        cache.register_owned(sample_icon("z", "z")),
        Err(DynamicIconError::ZeroCapacity)
    );
}

#[cfg(panic = "unwind")]
#[test]
fn retain_with_evict_stays_consistent_when_callbacks_panic() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let unit = sample_icon("s", "x").approx_bytes();
    let mut cache = DynamicIconCache::new(DynamicIconLimits {
        max_entries: 8,
        max_bytes: unit * 8,
        shrink_min_capacity: 2,
    });
    let i1 = sample_icon("1", "a");
    let i2 = sample_icon("2", "b");
    let i3 = sample_icon("3", "c");
    let i4 = sample_icon("4", "d");
    let (r1, r2, r3, r4) = (i1.id(), i2.id(), i3.id(), i4.id());
    let id1 = cache.register_owned(i1).unwrap();
    let id2 = cache.register_owned(i2).unwrap();
    let id3 = cache.register_owned(i3).unwrap();
    let id4 = cache.register_owned(i4).unwrap();

    // Panic in `on_evict` after keeping `id1` and popping `id2`: `id2` stays evicted and
    // `len` / `bytes` reflect the remaining 3 entries.
    let mut evicted = Vec::new();
    let res = catch_unwind(AssertUnwindSafe(|| {
        cache.retain_with_evict(|id, _| id != id2, &mut |raw| {
            evicted.push(raw);
            panic!("on_evict panic");
        });
    }));
    assert!(res.is_err());
    assert_eq!(evicted, [r2]);
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.bytes(), unit * 3);
    assert!(
        cache.contains(id1) && !cache.contains(id2) && cache.contains(id3) && cache.contains(id4)
    );

    // Panic in `keep` on `id4` after evicting `id3`: `id3` is evicted while `id4` stays resident.
    let res = catch_unwind(AssertUnwindSafe(|| {
        cache.retain_with_evict(
            |id, _| {
                if id == id4 {
                    panic!("keep panic");
                }
                id != id3
            },
            &mut |raw| evicted.push(raw),
        );
    }));
    assert!(res.is_err());
    assert_eq!(evicted, [r2, r3]);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.bytes(), unit * 2);
    assert!(cache.contains(id1) && !cache.contains(id3) && cache.contains(id4));

    // Draining confirms `live` matches the actual `VecDeque` entry count.
    let mut remaining = Vec::new();
    cache.clear_with_evict(&mut |raw| remaining.push(raw));
    remaining.sort_unstable();
    let mut expected = [r1, r4];
    expected.sort_unstable();
    assert_eq!(remaining, expected);
    assert!(const_is_empty(&cache));
    assert_eq!(cache.bytes(), 0);
}
