use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{Selector, Tracked, el, region, region_with, tracked_reads};
use super::*;

pub(super) fn scope(cache: MemoCache) -> Guard {
    enter(cache, crate::Env::default(), crate::SystemAccent::DEFAULT, false, false, false, 0, true,
        [0; 6], (200.0, 200.0), crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)), false, false, None, LayoutRects::default())
}

#[test]
fn derived_cold_warm_key_and_selective_invalidation_outside_view() {
    let cache = Selector::new();
    let mut used = Tracked::new(3);
    let mut unused = Tracked::new(10);
    let calls = Cell::new(0);
    let compute = || { calls.set(calls.get() + 1); *used * 2 };
    let a = cache.get_or_compute("a", compute);
    let b = cache.get_or_compute("a", || panic!("warm hit"));
    assert_eq!(*a, 6);
    assert!(Rc::ptr_eq(&a, &b));
    *unused += 1;
    assert!(Rc::ptr_eq(&a, &cache.get_or_compute("a", || panic!("unread change"))));
    assert_eq!(*cache.get_or_compute("b", compute), 6);
    assert_eq!(calls.get(), 2);
    *used = 4;
    assert_eq!(*cache.get_or_compute("b", || *used * 2), 8);
    assert_eq!(*a, 6, "callers can retain an old snapshot");
}

#[test]
fn derived_nested_cold_and_warm_reads_reach_region_with() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let inner = Selector::new();
    let outer = Selector::new();
    let mut input = Tracked::new(3);
    let mut cache = MemoCache::default();
    for (key, expected_builds) in [(0, 1), (1, 2), (1, 2)] {
        let guard = scope(cache);
        region_with("derived-parent", key, || {
            let value = outer.get(|| *inner.get(|| *input) + 1);
            el().w(*value as f32)
        });
        cache = guard.finish().0;
        assert_eq!(cache.builds, expected_builds);
    }
    *input = 7;
    let guard = scope(cache);
    let result = region_with("derived-parent", 1, || el().w(*outer.get(|| *inner.get(|| *input) + 1) as f32));
    let cache = guard.finish().0;
    assert_eq!(cache.builds, 3, "warm outer hits must propagate inner dependencies");
    assert_eq!(*outer.get(|| panic!("already recomputed")), 8);
    assert!(result.cold.has_memo());
    assert!(!region_warnings().iter().any(|w| w.contains("derived-parent")));
}

#[test]
fn derived_inner_warm_hit_reaches_new_outer_recording() {
    let inner = Selector::new();
    let outer = Selector::new();
    let mut input = Tracked::new(1);
    inner.get(|| *input);
    assert_eq!(*outer.get(|| *inner.get(|| panic!("inner warm")) + 1), 2);
    *input = 5;
    assert_eq!(*outer.get(|| *inner.get(|| *input) + 1), 6);
}

#[test]
fn derived_panics_restore_enclosing_recorder_and_keep_old_entry() {
    let cache = Selector::new();
    let mut input = Tracked::new(1);
    let mut after = Tracked::new(2);
    let mut failed = Tracked::new(3);
    let first = cache.get_or_compute(0, || *input);
    let (_, reads) = tracked_reads(|| {
        assert!(catch_unwind(AssertUnwindSafe(|| cache.get_or_compute(1, || {
            let _ = *failed;
            panic!("compute failed");
        }))).is_err());
        let _ = *after;
        cache.get_or_compute(0, || panic!("previous entry intact"));
    });
    *failed += 1;
    assert!(!reads.changed(), "failed computation's frame was discarded");
    *after += 1;
    assert!(reads.changed(), "reads after the panic reach the parent");
    assert!(Rc::ptr_eq(&first, &cache.get_or_compute(0, || panic!("old entry"))));
    *input += 1;
    assert_eq!(*cache.get_or_compute(0, || *input), 2);
}

#[test]
fn derived_empty_caches_are_independent_and_dependencies_are_replaced() {
    let a = Selector::default();
    let b = Selector::default();
    let mut left = Tracked::new(1);
    let mut right = Tracked::new(2);
    let choose_left = Tracked::new(Cell::new(true));
    let get = || a.get(|| if choose_left.get() { *left } else { *right });
    assert_eq!(*get(), 1);
    choose_left.set(false);
    Tracked::touch(&choose_left);
    let switched = get();
    assert_eq!(*switched, 2);
    *left += 1;
    assert!(Rc::ptr_eq(&switched, &a.get(|| panic!("obsolete dependency"))));
    assert_eq!(*b.get(|| 99), 99);
    *right += 1;
    assert_eq!(*a.get(|| *right), 3);
}

#[test]
fn derived_replays_into_plain_region_after_poll_warmup() {
    let derived = Selector::new();
    let mut input = Tracked::new(12);
    derived.get(|| *input);
    let guard = scope(MemoCache::default());
    region("derived-poll", || el().w(*derived.get(|| panic!("poll warmed it")) as f32));
    let cache = guard.finish().0;
    *input += 1;
    let guard = scope(cache);
    region("derived-poll", || el().w(*derived.get(|| *input) as f32));
    assert_eq!(guard.finish().0.builds, 2);
}

#[test]
fn derived_direct_and_mutual_reentry_unwind_and_restore_recording() {
    let a = Selector::<u32>::new();
    let b = Selector::<u32>::new();
    let mut input = Tracked::new(4);
    let (_, reads) = tracked_reads(|| {
        let panic = catch_unwind(AssertUnwindSafe(|| a.get(|| *a.get(|| 0))));
        assert!(panic.is_err(), "direct recursion must unwind, not overflow");
        let panic = catch_unwind(AssertUnwindSafe(|| a.get(|| *b.get(|| *a.get(|| 0)))));
        assert!(panic.is_err(), "mutual recursion must unwind");
        a.get(|| *input);
    });
    *input += 1;
    assert!(reads.changed(), "the parent recorder survives both failures");
    assert_eq!(*a.get(|| *input), 5);
    assert_eq!(*b.get(|| 8), 8);

    // Re-entry must fail even if the old entry would otherwise be a hit.
    assert!(catch_unwind(AssertUnwindSafe(|| a.get_or_compute(9, || *a.get(|| 0)))).is_err());
    assert_eq!(*a.get(|| panic!("previous entry remains valid")), 5);
}

#[test]
fn derived_replacement_drops_old_value_after_releasing_borrow() {
    struct Value(Option<Box<dyn Fn()>>);
    impl Drop for Value {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() { f(); }
        }
    }
    let cache = Rc::new(Selector::new());
    let weak = Rc::downgrade(&cache);
    let dropped = Rc::new(Cell::new(false));
    let flag = dropped.clone();
    drop(cache.get_or_compute(0, || Value(Some(Box::new(move || {
        let cache = weak.upgrade().unwrap();
        cache.get_or_compute(1, || panic!("replacement should already be installed"));
        flag.set(true);
    })))));
    cache.get_or_compute(1, || Value(None));
    assert!(dropped.get());
}
#[test]
fn derived_get_eq_inside_region_reuses_rc_and_never_pins_stale() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let parity = Selector::new();
    let mut input = Tracked::new(2u32);
    let mut cache = MemoCache::default();
    let mut first_rc: Option<Rc<bool>> = None;

    let guard = scope(cache);
    region("derived-eq", || {
        let even = parity.get_eq(|| (*input).is_multiple_of(2));
        first_rc = Some(even.clone());
        el().w(if *even { 10.0 } else { 20.0 })
    });
    cache = guard.finish().0;
    assert_eq!(cache.builds, 1);

    // Same parity: outer region still rebuilds when `parity` was not revalidated ahead of the
    // region (conservatively dirty), while `Selector::get_eq` reuses the original `Rc<bool>`.
    *input = 4;
    let mut reused = false;
    let guard = scope(cache);
    region("derived-eq", || {
        let even = parity.get_eq(|| (*input).is_multiple_of(2));
        reused = Rc::ptr_eq(first_rc.as_ref().unwrap(), &even);
        el().w(if *even { 10.0 } else { 20.0 })
    });
    cache = guard.finish().0;
    assert_eq!(cache.builds, 2);
    assert!(reused, "equal recompute inside region reuses existing Rc");

    // Flipping parity updates the region instead of pinning to stale `true`.
    *input = 5;
    let mut saw_even = true;
    let guard = scope(cache);
    region("derived-eq", || {
        let even = parity.get_eq(|| (*input).is_multiple_of(2));
        saw_even = *even;
        el().w(if *even { 10.0 } else { 20.0 })
    });
    cache = guard.finish().0;
    assert_eq!(cache.builds, 3);
    assert!(!saw_even);
    assert!(!region_warnings().iter().any(|w| w.contains("derived-eq")));
}

#[test]
fn region_invalidates_when_dropped_tracked_slot_is_reused() {
    std::thread::spawn(|| {
        let mut cell = Some(Tracked::new(10u32));
        let old_id = Tracked::id(cell.as_ref().unwrap());
        let old_tok = Tracked::token(cell.as_ref().unwrap());
        let mut cache = MemoCache::default();

        let guard = scope(cache);
        region("aba-region", || el().w(**cell.as_ref().unwrap() as f32));
        cache = guard.finish().0;
        assert_eq!(cache.builds, 1);

        // Drop and immediately allocate a replacement on the same thread: reuses the internal
        // slab slot via LOCAL_FREE while issuing a fresh never-reused Tracked::id and token.
        drop(cell.take());
        let replacement = Tracked::new(10u32);
        assert_ne!(Tracked::id(&replacement), old_id);
        assert_ne!(Tracked::token(&replacement), old_tok);
        cell = Some(replacement);

        let guard = scope(cache);
        region("aba-region", || el().w(**cell.as_ref().unwrap() as f32));
        cache = guard.finish().0;
        assert_eq!(cache.builds, 2, "recycled slot generation mismatch must invalidate region");

        // Next frame hits cache cleanly with the replacement cell's generation.
        let guard = scope(cache);
        region("aba-region", || el().w(**cell.as_ref().unwrap() as f32));
        cache = guard.finish().0;
        assert_eq!(cache.builds, 2, "live replacement cell caches normally");
    })
    .join()
    .expect("region ABA thread panicked");
}

#[test]
fn a11y_active_read_replays_on_reuse_and_invalidates_on_flip() {
    let enter_a11y = |cache: MemoCache, a11y: bool| {
        enter(
            cache,
            crate::Env::default(),
            crate::SystemAccent::DEFAULT,
            false,
            false,
            false,
            0,
            true,
            [0; 6],
            (200.0, 200.0),
            crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
            false,
            a11y,
            None,
            LayoutRects::default(),
        )
    };
    let builds = Cell::new(0usize);
    let run = |cache: MemoCache, a11y: bool| {
        let guard = enter_a11y(cache, a11y);
        let _ = memo("a11y-outer", 0u32, || {
            memo("a11y-inner", 0u32, || {
                builds.set(builds.get() + 1);
                read_a11y_active(a11y);
                el()
            })
        });
        guard.finish()
    };
    let (cache, rep0) = run(MemoCache::default(), false);
    assert_eq!((builds.get(), rep0.a11y_active), (1, false));
    // Reused nested memo replays `a11y_active` to the enclosing build.
    let (cache, rep1) = run(cache, false);
    assert_eq!((builds.get(), rep1.a11y_active), (1, true));
    // Flipping `false -> true` invalidates and rebuilds.
    let (cache, rep2) = run(cache, true);
    assert_eq!((builds.get(), rep2.a11y_active), (2, false));
    let (cache, rep3) = run(cache, true);
    assert_eq!((builds.get(), rep3.a11y_active), (2, true));
    // Flipping `true -> false` invalidates and rebuilds again.
    let (_cache, rep4) = run(cache, false);
    assert_eq!((builds.get(), rep4.a11y_active), (3, false));
}

#[test]
fn system_screen_reader_read_replays_on_reuse_and_invalidates_only_reader() {
    let flag = Rc::new(Cell::new(false));
    let reader_builds = Cell::new(0usize);
    let sibling_builds = Cell::new(0usize);
    let run = |cache: MemoCache| {
        let guard = scope(cache);
        let _ = memo("sr-outer", 0u32, || {
            memo("sr-inner", 0u32, || {
                reader_builds.set(reader_builds.get() + 1);
                read_system_screen_reader(&flag, flag.get());
                el()
            })
        });
        let _ = memo("sr-unrelated", 0u32, || {
            sibling_builds.set(sibling_builds.get() + 1);
            el()
        });
        guard.finish()
    };
    let (cache, rep0) = run(MemoCache::default());
    assert_eq!((reader_builds.get(), sibling_builds.get(), rep0.system_screen_reader), (1, 1, false));
    // Reused nested memo replays `system_screen_reader` to the enclosing build.
    let (cache, rep1) = run(cache);
    assert_eq!((reader_builds.get(), sibling_builds.get(), rep1.system_screen_reader), (1, 1, true));
    // Flipping `false -> true` rebuilds only the reading memo; unrelated sibling stays cached.
    flag.set(true);
    let (cache, rep2) = run(cache);
    assert_eq!((reader_builds.get(), sibling_builds.get(), rep2.system_screen_reader), (2, 1, false));
    let (cache, rep3) = run(cache);
    assert_eq!((reader_builds.get(), sibling_builds.get(), rep3.system_screen_reader), (2, 1, true));
    // Flipping `true -> false` rebuilds only the reading memo again.
    flag.set(false);
    let (_cache, rep4) = run(cache);
    assert_eq!((reader_builds.get(), sibling_builds.get(), rep4.system_screen_reader), (3, 1, false));
}
