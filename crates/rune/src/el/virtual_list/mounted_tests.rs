use super::*;

#[test]
fn virtual_list_commit_mounted_matches_fresh_sets_through_window_and_key_changes() {
    let mut list = VirtualList { indexed: true, ..Default::default() };
    list.set_estimate(20.0);
    let mut keys: Vec<_> = (0..100).map(|i| format!("row-{i}")).collect();
    for step in 0..300 {
        // Include replacements/reorders with unchanged window indices, and sticky headers
        // outside the contiguous window. An index-only shortcut would retain stale keys.
        match step % 4 {
            0 => keys.rotate_left(3),
            1 => keys[step % 100] = format!("new-{step}"),
            2 => keys.reverse(),
            _ => {}
        }
        list.set_keys(keys.clone(), step as u64, None);
        let start = (step * 17) % 75;
        list.range = start..start + 25;
        list.pinned_header = (start > 0 && step % 2 == 0).then_some(0);
        let expected: HashSet<String> = list.mounted_indices().map(|i| list.keys[i].as_str().to_owned()).collect();
        list.commit_mounted();
        assert_eq!(list.shown, expected);
        assert_eq!(list.mounted, Some(Mounted::of(&list)));

        let before = crate::tooling::test_alloc::allocs();
        list.commit_mounted();
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0, "unchanged window allocates nothing");
    }
    list.range = 0..0;
    list.pinned_header = None;
    list.indexed = false;
    list.commit_mounted();
    assert!(list.shown.is_empty());
    assert!(list.mounted.is_none());
}

#[test]
fn virtual_list_commit_mounted_releases_oversized_window_storage() {
    let mut list = VirtualList::default();
    list.set_keys((0..10_000).map(|i| format!("r{i}")).collect(), 0, None);
    list.range = 0..10_000;
    list.commit_mounted();
    list.range = 9_975..10_000;
    list.commit_mounted();
    assert_eq!(list.shown.len(), 25);
    assert!(list.shown.capacity() < 200);
}

#[test]
fn prepare_for_park_preserves_last_measured_viewport() {
    let mut list = VirtualList { viewport: 720.0, indexed: true, ..Default::default() };
    list.set_estimate(40.0);
    list.set_keys((0..20).map(|i| format!("r{i}")).collect(), 0, None);
    list.range = 0..10;
    list.commit_mounted();
    assert_eq!(list.last_measured_viewport, 720.0);

    // Parking zeros live `viewport` while keeping `last_measured_viewport` warm.
    list.prepare_for_park();
    assert_eq!(list.viewport, 0.0);
    assert_eq!(list.last_measured_viewport, 720.0);

    // Parking again while `viewport == 0.0` (or non-finite) must never clobber the saved extent.
    list.viewport = f32::NAN;
    list.prepare_for_park();
    assert_eq!(list.viewport, 0.0);
    assert_eq!(list.last_measured_viewport, 720.0);

    // A fresh non-zero measurement updates `last_measured_viewport` on park even without commit_mounted.
    list.viewport = 640.0;
    list.prepare_for_park();
    assert_eq!(list.viewport, 0.0);
    assert_eq!(list.last_measured_viewport, 640.0);
}

#[test]
fn restored_tab_seeds_last_measured_viewport_and_budgets_instant_pinned_switch() {
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct Tabs {
        tab: usize,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                100,
                50.0,
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, i| {
                    built.borrow_mut().push((tab, i));
                    el().w_full().h(50.0).fill(Color::WHITE)
                },
            );
        // Auto-height wrappers around fixed chrome mirror real app headers/composers whose height
        // is unknown before layout, so `scroll_bound` falls back to the 1000 pt window height
        // while the laid-out scroll viewport is 700 pt.
        col().w_full().h_full().children([
            col().key("header").w_full().child(el().w_full().h(100.0)),
            col()
                .key(format!("scroll-{tab}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(list),
            col().key("composer").w_full().child(el().w_full().h(200.0)),
        ])
    }

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        Tabs { tab: 0, built: built.clone() },
        view,
        (400.0, 1000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    let path0 = "#0/scroll-0/rows-0";
    assert_eq!(rt.commit.virtuals()[path0].viewport, 700.0);
    assert_eq!(rt.commit.virtuals()[path0].last_measured_viewport, 700.0);

    // Switch to Tab 1 via `tx.instant()` (`!lands`): Tab 0 parks with `last_measured_viewport = 700.0`,
    // and fresh pinned Tab 1 budgets Frame 0 under `SelectBudget::PinnedFirst`.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.instant();
    });
    let anim_t1 = rt.frame(1.0 / 120.0);
    let path1 = "#0/scroll-1/rows-1";
    assert!(anim_t1, "fresh instant pinned tab schedules deferred overscan fill");
    assert!(
        rt.commit.virtuals()[path1].range.len() <= 21,
        "fresh instant pinned tab must use PinnedFirst instead of full 32-row floor: {:?}",
        rt.commit.virtuals()[path1].range,
    );
    while rt.frame(1.0 / 120.0) {}

    // Switch back to parked Tab 0 via `tx.instant()` (`!lands`): restored `last_measured_viewport`
    // seeds `700.0` instead of the `1000.0` window height, mounting only 14 visible + 1 guard = 15
    // rows on Frame 0 instead of 21 (for 1000 pt) or 32 (full pinned floor).
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 0;
        tx.instant();
    });
    let anim_t0 = rt.frame(1.0 / 120.0);
    let t0_built: Vec<usize> = built
        .borrow()
        .iter()
        .filter(|&&(t, _)| t == 0)
        .map(|&(_, i)| i)
        .collect();
    assert_eq!(
        rt.commit.virtuals()[path0].range,
        85..100,
        "restored tab must seed 700 pt viewport (14 visible + 1 guard = 15 rows), built {t0_built:?}",
    );
    assert_eq!(t0_built.len(), 15, "zero synchronous offscreen rows built for 300 pt chrome");
    assert!(anim_t0 && rt.commit.virtuals()[path0].has_deferred_overscan_fill());
    assert_eq!(rt.commit.virtuals()[path0].last_measured_viewport, 700.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(!rt.commit.virtuals()[path0].has_deferred_overscan_fill());

    // Resize window while Tab 0 is parked: `park_env` mismatch ignores stale `700.0` seed and
    // records the new 500 pt scrollport extent cleanly.
    rt.update(|s, tx| {
        s.tab = 1;
        tx.instant();
    });
    while rt.frame(1.0 / 120.0) {}
    rt.set_viewport((400.0, 800.0), 1.0);
    while rt.frame(1.0 / 120.0) {}
    rt.update(|s, tx| {
        s.tab = 0;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.commit.virtuals()[path0].viewport, 500.0);
    assert_eq!(rt.commit.virtuals()[path0].last_measured_viewport, 500.0);
    assert_eq!(rt.scroll_pinned("scroll-0"), Some(true));
    let v0 = &rt.commit.virtuals()[path0];
    assert!(!v0.viewport_uncovered(v0.max_offset(), true));
}
