use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec, Selector, Tracked, col, el, region, region_with};
use super::*;
use super::derived_tests::scope;

fn rows() -> El {
    col().growth(GrowthSpec::default()).virtual_rows(100, 20.0,
        |_: &Tracked<f32>, i| format!("row-{i}").into(),
        |s: &Tracked<f32>, _| el().w(**s).h(20.0))
}

#[test]
fn virtual_list_late_reads_invalidate_region_and_all_ancestors() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let mut input = Tracked::<f32>::new(30.0);
    let guard = scope(MemoCache::default());
    let mut tree = region("lazy-outer", || col().child(region("lazy-inner", rows)));
    let mut cache = guard.finish().0;
    tree.expand_memo();
    let mut list = tree.children.remove(0);
    list.expand_memo();
    let source = list.cold.virtual_rows.as_ref().unwrap();
    // Layout can run after the region closure AND its memo scope returned.
    source.build_row(crate::states::StatesRef::one(&input), 0);
    assert_eq!(cache.builds, 2);
    let original = (cache.entries["lazy-outer"].built.id, cache.entries["lazy-outer/lazy-inner"].built.id);
    for _ in 0..2 {
        let guard = scope(cache);
        region("lazy-outer", || col().child(region("lazy-inner", rows)));
        cache = guard.finish().0;
        assert_eq!((cache.entries["lazy-outer"].built.id, cache.entries["lazy-outer/lazy-inner"].built.id),
            original, "warm regions retain the same shared late reads");
    }
    *input = 60.0;
    let guard = scope(cache);
    region("lazy-outer", || col().child(region("lazy-inner", rows)));
    let cache = guard.finish().0;
    assert_ne!(cache.entries["lazy-outer"].built.id, original.0);
    assert_ne!(cache.entries["lazy-outer/lazy-inner"].built.id, original.1);
    assert!(!region_warnings().iter().any(|w| w.contains("lazy-")));
}

#[test]
fn virtual_list_reads_reach_new_parent_when_child_is_reused() {
    let mut input = Tracked::<f32>::new(10.0);
    let mut cache = MemoCache::default();
    for key in 0..2 {
        let guard = scope(cache);
        let mut tree = region_with("parent", key, || col().child(region("child", rows)));
        tree.expand_memo();
        let mut list = tree.children.remove(0);
        list.expand_memo();
        list.cold.virtual_rows.as_ref().unwrap().build_row(crate::states::StatesRef::one(&input), 0);
        cache = guard.finish().0;
    }
    assert_eq!(cache.builds, 3);
    *input = 20.0;
    let guard = scope(cache);
    region_with("parent", 1, || col().child(region("child", rows)));
    assert_eq!(guard.finish().0.builds, 5);
}

#[derive(Default)]
struct State {
    value: Tracked<f32>,
    other: Tracked<u32>,
    late: Tracked<f32>,
    derived: Selector<f32>,
    builds: std::cell::Cell<usize>,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    region("virtual-list-owner", || {
        col().size(200.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_overscan(0.0, 0.0).virtual_rows(100, 20.0,
                    |_: &State, i| format!("r{i}").into(),
                    |s: &State, i| {
                        s.builds.set(s.builds.get() + 1);
                        let width = if i >= 30 { *s.late } else { *s.derived.get(|| *s.value) };
                        el().h(20.0).w(width).child(el().key(format!("value-{}", width as u32)))
                    }))
    })
}

#[test]
fn virtual_list_runtime_keeps_rows_and_tracks_scroll_only_builds() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let mut rt = Runtime::new(State { value: 30.0.into(), late: 70.0.into(), ..State::default() },
        view, (200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.settle_all();
    rt.invalidate();
    rt.frame(0.0);
    let built = rt.state.builds.get();
    rt.update(|s, _| *s.other += 1);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), built, "unrelated updates keep mounted rows");
    rt.update(|s, _| *s.value = 40.0);
    rt.frame(0.0);
    assert!(rt.state.builds.get() > built);
    assert!(rt.find("value-40").is_some());

    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let rebuilds = rt.stats.rebuilds;
    rt.wheel(100.0, 60.0, -800.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rebuilds, "scroll mounts rows without running view");
    assert!(rt.find("value-70").is_some());
    rt.update(|s, _| *s.late = 90.0);
    rt.frame(0.0);
    assert!(rt.find("value-90").is_some(), "newly mounted rows' reads invalidate their owner");
    assert!(!region_warnings().iter().any(|w| w.contains("virtual-list-owner")));
}

#[test]
fn virtual_list_nested_region_reads_and_nested_lazy_lists_propagate() {
    let mut input = Tracked::<f32>::new(20.0);
    let guard = scope(MemoCache::default());
    let mut tree = region("nested-lazy", || col().virtual_rows(1, 20.0,
        |_: &Tracked<f32>, _| "outer-row".into(),
        |_: &Tracked<f32>, _| region("row-region", rows)));
    tree.expand_memo();
    let mut row = tree.cold.virtual_rows.as_ref().unwrap().build_row(crate::states::StatesRef::one(&input), 0);
    row.expand_memo();
    row.cold.virtual_rows.as_ref().unwrap().build_row(crate::states::StatesRef::one(&input), 0);
    let cache = guard.finish().0;
    *input = 40.0;
    assert!(!cache.entries["nested-lazy"].reads.hold());
}

#[test]
fn virtual_list_panicking_row_restores_read_frames() {
    let guard = scope(MemoCache::default());
    let mut tree = region("panic-lazy", || col().virtual_rows(1, 20.0,
        |_: &(), _| "row".into(), |_: &(), _| panic!("row failed")));
    tree.expand_memo();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tree.cold.virtual_rows.as_ref().unwrap().build_row(crate::states::StatesRef::one(&()), 0)
    })).is_err());
    assert!(SCOPES.with_borrow(|s| s.last().unwrap().reads.is_empty()));
    guard.finish();
}

#[test]
fn virtual_list_full_rebuild_replaces_obsolete_dependencies() {
    let mut first = Tracked::<f32>::new(10.0);
    let mut second = Tracked::<f32>::new(20.0);
    let guard = scope(MemoCache::default());
    let mut tree = region("replace-row-deps", rows);
    tree.expand_memo();
    let source = tree.cold.virtual_rows.as_ref().unwrap();
    source.record(|| source.build_row(crate::states::StatesRef::one(&first), 0));
    source.record(|| source.build_row(crate::states::StatesRef::one(&second), 0));
    let cache = guard.finish().0;
    *first = 30.0;
    assert!(cache.entries["replace-row-deps"].reads.hold());
    *second = 40.0;
    assert!(!cache.entries["replace-row-deps"].reads.hold());
}
