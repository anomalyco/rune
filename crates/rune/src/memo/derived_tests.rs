use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use crate::{Derived, Tracked, el, region, region_with, tracked_reads};
use super::*;

pub(super) fn scope(cache: MemoCache) -> Guard {
    enter(cache, crate::Env::default(), crate::SystemAccent::DEFAULT, false, false, 0, true,
        [0; 6], (200.0, 200.0), None, LayoutRects::default())
}

#[test]
fn derived_cold_warm_key_and_selective_invalidation_outside_view() {
    let cache = Derived::new();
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
    let inner = Derived::new();
    let outer = Derived::new();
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
    assert!(result.memo.is_some());
    assert!(!region_warnings().iter().any(|w| w.contains("derived-parent")));
}

#[test]
fn derived_inner_warm_hit_reaches_new_outer_recording() {
    let inner = Derived::new();
    let outer = Derived::new();
    let mut input = Tracked::new(1);
    inner.get(|| *input);
    assert_eq!(*outer.get(|| *inner.get(|| panic!("inner warm")) + 1), 2);
    *input = 5;
    assert_eq!(*outer.get(|| *inner.get(|| *input) + 1), 6);
}

#[test]
fn derived_panics_restore_enclosing_recorder_and_keep_old_entry() {
    let cache = Derived::new();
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
    let a = Derived::default();
    let b = Derived::default();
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
    let derived = Derived::new();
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
