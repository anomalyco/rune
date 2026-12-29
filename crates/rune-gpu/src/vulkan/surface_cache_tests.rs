use core::cell::Cell;
use core::num::NonZeroUsize;

use super::{
    DisplayKey, MAX_INFO_BYTES, MAX_INFO_ENTRIES, MAX_SUPPORT_ENTRIES, SupportKey,
    SurfaceQueryCache, extent_is_unconstrained,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FakeCaps {
    cur: (u32, u32),
    max: (u32, u32),
    tag: u32,
}

impl FakeCaps {
    const fn wayland(tag: u32) -> Self {
        Self { cur: (u32::MAX, u32::MAX), max: (16384, 16384), tag }
    }

    const fn cacheable(&self) -> bool {
        extent_is_unconstrained(self.cur.0, self.cur.1, self.max.0, self.max.1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FakeErr {
    Unsupported,
    Driver,
}

fn dkey(phd: u64, dpy: usize) -> DisplayKey {
    DisplayKey { physical_device: phd, display: NonZeroUsize::new(dpy).unwrap() }
}

#[test]
fn reuses_queries_across_surfaces_and_resizes_on_same_display_and_device() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let key = Some(dkey(1, 0x1000));
    let support_calls = Cell::new(0usize);
    let caps_calls = Cell::new(0usize);
    let fmt_calls = Cell::new(0usize);
    let mode_calls = Cell::new(0usize);

    // Initial get_capabilities on surface 0.
    let info = cache
        .get_or_query_info::<FakeErr>(
            key,
            false,
            || { caps_calls.set(caps_calls.get() + 1); Ok(FakeCaps::wayland(1)) },
            || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![44, 50]) },
            || { mode_calls.set(mode_calls.get() + 1); Ok(vec![2, 1]) },
            FakeCaps::cacheable,
        )
        .unwrap();
    assert!(!info.from_cache);
    assert_eq!((caps_calls.get(), fmt_calls.get(), mode_calls.get()), (1, 1, 1));

    // Three sequential surfaces, each configured at 128x80 and resized to 160x80.
    for _surface in 0..3 {
        for _width in [128u32, 160u32] {
            let tag = cache
                .plan_with_retry(
                    key,
                    0,
                    || { support_calls.set(support_calls.get() + 1); Ok(true) },
                    || { caps_calls.set(caps_calls.get() + 1); Ok(FakeCaps::wayland(99)) },
                    || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![44]) },
                    || { mode_calls.set(mode_calls.get() + 1); Ok(vec![2]) },
                    FakeCaps::cacheable,
                    || FakeErr::Unsupported,
                    |e| *e == FakeErr::Unsupported,
                    |caps, fmts, modes| {
                        assert_eq!(fmts, &[44, 50]);
                        assert_eq!(modes, &[2, 1]);
                        Ok(caps.tag)
                    },
                )
                .unwrap();
            assert_eq!(tag, 1);
        }
    }
    assert_eq!((support_calls.get(), caps_calls.get(), fmt_calls.get(), mode_calls.get()), (1, 1, 1, 1));
}

#[test]
fn non_wayland_surfaces_bypass_cache() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let calls = Cell::new(0usize);
    for _ in 0..3 {
        let info = cache
            .get_or_query_info::<FakeErr>(
                None,
                false,
                || { calls.set(calls.get() + 1); Ok(FakeCaps::wayland(1)) },
                || Ok(vec![44]),
                || Ok(vec![2]),
                FakeCaps::cacheable,
            )
            .unwrap();
        assert!(!info.from_cache);
        let (ok, cached) = cache.get_or_query_support::<FakeErr>(None, false, || Ok(true)).unwrap();
        assert!(ok && !cached);
    }
    assert_eq!(calls.get(), 3);
    assert_eq!(cache.stats(), (0, 0, 0));
}

#[test]
fn isolates_distinct_devices_displays_and_queue_families() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let a = dkey(1, 0x1000);
    let b = dkey(2, 0x1000);
    let c = dkey(1, 0x2000);

    for (k, tag) in [(a, 10), (b, 20), (c, 30)] {
        let info = cache
            .get_or_query_info::<FakeErr>(
                Some(k),
                false,
                || Ok(FakeCaps::wayland(tag)),
                || Ok(vec![tag]),
                || Ok(vec![2]),
                FakeCaps::cacheable,
            )
            .unwrap();
        assert_eq!(info.caps.tag, tag);
    }
    let hit_b = cache
        .get_or_query_info::<FakeErr>(
            Some(b),
            false,
            || panic!("unexpected caps miss"),
            || panic!("unexpected fmt miss"),
            || panic!("unexpected mode miss"),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(hit_b.caps.tag, 20);
    assert!(hit_b.from_cache);

    let (q0, c0) = cache
        .get_or_query_support::<FakeErr>(Some(SupportKey { display: a, queue_family: 0 }), false, || Ok(true))
        .unwrap();
    let (q1, c1) = cache
        .get_or_query_support::<FakeErr>(Some(SupportKey { display: a, queue_family: 1 }), false, || Ok(false))
        .unwrap();
    assert!((q0, c0) == (true, false) && (q1, c1) == (false, false));

    // Invalidating display 0x1000 removes `a` and `b` (and their support) while keeping `c`.
    cache.invalidate_display(NonZeroUsize::new(0x1000).unwrap());
    let (info_len, _, support_len) = cache.stats();
    assert_eq!((info_len, support_len), (1, 0));
    let hit_c = cache
        .get_or_query_info::<FakeErr>(
            Some(c),
            false,
            || panic!("c should remain cached"),
            || panic!("c should remain cached"),
            || panic!("c should remain cached"),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(hit_c.caps.tag, 30);
}

#[test]
fn fixed_or_zero_extent_caps_are_requeried_while_formats_stay_cached() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let key = Some(dkey(1, 0x1000));
    let caps_calls = Cell::new(0usize);
    let fmt_calls = Cell::new(0usize);

    let first = cache
        .get_or_query_info::<FakeErr>(
            key,
            false,
            || {
                caps_calls.set(caps_calls.get() + 1);
                Ok(FakeCaps { cur: (128, 80), max: (4096, 4096), tag: 1 })
            },
            || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![44]) },
            || Ok(vec![2]),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(first.caps.cur, (128, 80));

    // Zero max extent (occluded) is also not cached.
    let second = cache
        .get_or_query_info::<FakeErr>(
            key,
            false,
            || {
                caps_calls.set(caps_calls.get() + 1);
                Ok(FakeCaps { cur: (u32::MAX, u32::MAX), max: (0, 0), tag: 2 })
            },
            || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![99]) },
            || Ok(vec![2]),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(second.caps.tag, 2);
    assert_eq!(&*second.formats, &[44]);
    assert_eq!((caps_calls.get(), fmt_calls.get()), (2, 1));

    // Once unconstrained caps are returned, subsequent calls stop re-querying caps.
    for _ in 0..2 {
        let next = cache
            .get_or_query_info::<FakeErr>(
                key,
                false,
                || { caps_calls.set(caps_calls.get() + 1); Ok(FakeCaps::wayland(3)) },
                || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![99]) },
                || Ok(vec![2]),
                FakeCaps::cacheable,
            )
            .unwrap();
        assert_eq!(next.caps.tag, 3);
    }
    assert_eq!((caps_calls.get(), fmt_calls.get()), (3, 1));
}

#[test]
fn plan_retries_once_with_fresh_query_on_unsupported_cached_format_or_support() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let key = Some(dkey(1, 0x1000));
    let hdr_enabled = Cell::new(false);
    let fmt_calls = Cell::new(0usize);

    let run = |want_fmt: u32| {
        cache.plan_with_retry(
            key,
            0,
            || Ok(true),
            || Ok(FakeCaps::wayland(1)),
            || {
                fmt_calls.set(fmt_calls.get() + 1);
                Ok(if hdr_enabled.get() { vec![44, 97] } else { vec![44] })
            },
            || Ok(vec![2]),
            FakeCaps::cacheable,
            || FakeErr::Unsupported,
            |e| *e == FakeErr::Unsupported,
            |_, fmts, _| if fmts.contains(&want_fmt) { Ok(want_fmt) } else { Err(FakeErr::Unsupported) },
        )
    };

    assert_eq!(run(44), Ok(44));
    assert_eq!(fmt_calls.get(), 1);

    // Compositor now advertises format 97 (e.g. HDR); cached miss triggers one refresh and succeeds.
    hdr_enabled.set(true);
    assert_eq!(run(97), Ok(97));
    assert_eq!(fmt_calls.get(), 2);

    // Truly unsupported format retries once from cache, then returns Unsupported without looping.
    assert_eq!(run(999), Err(FakeErr::Unsupported));
    assert_eq!(fmt_calls.get(), 3);

    // Non-Unsupported errors do not trigger a retry.
    let err = cache.plan_with_retry(
        key,
        0,
        || Ok(true),
        || Ok(FakeCaps::wayland(1)),
        || { fmt_calls.set(fmt_calls.get() + 1); Ok(vec![44, 97]) },
        || Ok(vec![2]),
        FakeCaps::cacheable,
        || FakeErr::Unsupported,
        |e| *e == FakeErr::Unsupported,
        |_, _, _| Err::<(), _>(FakeErr::Driver),
    );
    assert_eq!(err, Err(FakeErr::Driver));
    assert_eq!(fmt_calls.get(), 3);

    // Cached `false` support is also refreshed once before failing.
    let sup_key = SupportKey { display: dkey(1, 0x1000), queue_family: 2 };
    assert_eq!(cache.get_or_query_support::<FakeErr>(Some(sup_key), false, || Ok(false)), Ok((false, false)));
    let sup_calls = Cell::new(0usize);
    let ok = cache.plan_with_retry(
        key,
        2,
        || { sup_calls.set(sup_calls.get() + 1); Ok(true) },
        || Ok(FakeCaps::wayland(1)),
        || Ok(vec![44]),
        || Ok(vec![2]),
        FakeCaps::cacheable,
        || FakeErr::Unsupported,
        |e| *e == FakeErr::Unsupported,
        |_, _, _| Ok(()),
    );
    assert_eq!(ok, Ok(()));
    assert_eq!(sup_calls.get(), 1);
}

#[test]
fn invalidation_during_inflight_query_prevents_stale_insert() {
    let cache: SurfaceQueryCache<FakeCaps, u32, u32> = SurfaceQueryCache::new();
    let key = dkey(1, 0x1000);

    let stale = cache
        .get_or_query_info::<FakeErr>(
            Some(key),
            false,
            || {
                cache.invalidate(key);
                Ok(FakeCaps::wayland(1))
            },
            || Ok(vec![44]),
            || Ok(vec![2]),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(stale.caps.tag, 1);
    assert_eq!(cache.stats(), (0, 0, 0));
}

#[test]
fn enforces_entry_and_byte_bounds_and_skips_empty_formats() {
    let cache: SurfaceQueryCache<FakeCaps, u64, u32> = SurfaceQueryCache::new();

    // Empty format list is returned but never cached.
    let empty = cache
        .get_or_query_info::<FakeErr>(
            Some(dkey(1, 0x999)),
            false,
            || Ok(FakeCaps::wayland(0)),
            || Ok(Vec::new()),
            || Ok(vec![2]),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert!(empty.formats.is_empty());
    assert_eq!(cache.stats().0, 0);

    // Entry cap on info and support.
    for i in 1..=(MAX_INFO_ENTRIES + 4) {
        cache
            .get_or_query_info::<FakeErr>(
                Some(dkey(1, i)),
                false,
                || Ok(FakeCaps::wayland(i as u32)),
                || Ok(vec![i as u64]),
                || Ok(vec![2]),
                FakeCaps::cacheable,
            )
            .unwrap();
    }
    for q in 0..(MAX_SUPPORT_ENTRIES + 5) as u32 {
        cache
            .get_or_query_support::<FakeErr>(
                Some(SupportKey { display: dkey(1, 1), queue_family: q }),
                false,
                || Ok(true),
            )
            .unwrap();
    }
    let (info_len, info_bytes, support_len) = cache.stats();
    assert_eq!(info_len, MAX_INFO_ENTRIES);
    assert!(info_bytes <= MAX_INFO_BYTES);
    assert_eq!(support_len, MAX_SUPPORT_ENTRIES);

    // Oversized single entry is returned without blowing the byte budget.
    let huge_count = (MAX_INFO_BYTES / core::mem::size_of::<u64>()) + 16;
    let huge = cache
        .get_or_query_info::<FakeErr>(
            Some(dkey(9, 0x5000)),
            false,
            || Ok(FakeCaps::wayland(77)),
            || Ok(vec![1u64; huge_count]),
            || Ok(vec![2]),
            FakeCaps::cacheable,
        )
        .unwrap();
    assert_eq!(huge.formats.len(), huge_count);
    assert!(cache.stats().1 <= MAX_INFO_BYTES);

    // Two entries that each fit individually but together exceed MAX_INFO_BYTES evict the older one.
    let half_plus = (MAX_INFO_BYTES / core::mem::size_of::<u64>()) * 3 / 5;
    for dpy in [0x6001usize, 0x6002usize] {
        cache
            .get_or_query_info::<FakeErr>(
                Some(dkey(10, dpy)),
                false,
                || Ok(FakeCaps::wayland(1)),
                || Ok(vec![2u64; half_plus]),
                || Ok(vec![2]),
                FakeCaps::cacheable,
            )
            .unwrap();
    }
    let (len_after, bytes_after, _) = cache.stats();
    assert_eq!(len_after, 1);
    assert!(bytes_after <= MAX_INFO_BYTES);
}
