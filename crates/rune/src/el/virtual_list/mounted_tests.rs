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

    // Resize window while Tab 0 is parked: `park_env` mismatch ignores stale `700.0` seed,
    // falls back to the 800 pt window bound on Pass 1 (16 visible + 1 guard = 17 rows instead of
    // the stale 15-row seed), and records the new 500 pt scrollport extent cleanly.
    rt.update(|s, tx| {
        s.tab = 1;
        tx.instant();
    });
    while rt.frame(1.0 / 120.0) {}
    rt.set_viewport((400.0, 800.0), 1.0);
    while rt.frame(1.0 / 120.0) {}
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 0;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    let t0_resized_built: Vec<usize> = built
        .borrow()
        .iter()
        .filter(|&&(t, _)| t == 0)
        .map(|&(_, i)| i)
        .collect();
    assert_eq!(
        rt.commit.virtuals()[path0].range,
        83..100,
        "resized restore must ignore stale 700 pt seed and budget against 800 pt window: {t0_resized_built:?}",
    );
    assert_eq!(t0_resized_built.len(), 17, "Pass 1 builds 16 + 1 guard rows for 800 pt window");
    assert_eq!(rt.commit.virtuals()[path0].viewport, 500.0);
    assert_eq!(rt.commit.virtuals()[path0].last_measured_viewport, 500.0);
    assert_eq!(rt.scroll_pinned("scroll-0"), Some(true));
    let v0 = &rt.commit.virtuals()[path0];
    assert!(!v0.viewport_uncovered(v0.max_offset(), true));
    while rt.frame(1.0 / 120.0) {}

    // A subsequent switch away and back at 800 pt now seeds the updated 500 pt extent (10 + 1 = 11 rows).
    rt.update(|s, tx| {
        s.tab = 1;
        tx.instant();
    });
    while rt.frame(1.0 / 120.0) {}
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 0;
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    let t0_500_built: Vec<usize> = built
        .borrow()
        .iter()
        .filter(|&&(t, _)| t == 0)
        .map(|&(_, i)| i)
        .collect();
    assert_eq!(rt.commit.virtuals()[path0].range, 89..100);
    assert_eq!(t0_500_built.len(), 11, "re-parked tab seeds updated 500 pt scrollport extent");
}

#[test]
fn unpinning_repinning_and_shrinking_mid_fill_preserves_overscan_fill_state() {
    let empty = HashSet::default();

    // 1) Unpinning mid-PinnedFirst with edge == 0.0 preserves Deferred { pinned: false } until
    //    the unpinned target overscan fills completely.
    let mut v = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    v.set_estimate(30.0);
    v.set_overscan(Some((1.0, 0.0)));
    v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);

    v.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    v.commit_mounted();
    assert_eq!(v.range, 89..100);
    assert_eq!(v.overscan_fill(), OverscanFill::Deferred { pinned: true });

    let offset = v.max_offset();
    let shown = std::mem::take(&mut v.shown);
    v.select_with(offset, false, SelectBudget::Scroll(&shown), true);
    v.shown = shown;
    v.commit_mounted();
    assert_eq!(v.range, 84..100, "unpinning mid-fill advances upward overscan");
    assert_eq!(
        v.overscan_fill(),
        OverscanFill::Deferred { pinned: false },
        "incomplete unpinned overscan must stay Deferred instead of dropping to Settled",
    );
    assert!(v.has_deferred_overscan_fill());
    assert!(v.needs_window(offset, false), "zero-edge list must keep waking until overscan fills");

    for _ in 0..8 {
        if !v.has_deferred_overscan_fill() {
            break;
        }
        let shown = std::mem::take(&mut v.shown);
        v.select_with(offset, false, SelectBudget::Scroll(&shown), true);
        v.shown = shown;
        v.commit_mounted();
    }
    assert_eq!(v.range, 80..100, "unpinned fill reaches full 1.0 vp overscan");
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);
    assert!(!v.has_deferred_overscan_fill());
    assert!(!v.needs_window(offset, false));

    // 2) Unpinning mid-fill, repinning mid-fill, and then shrinking the list below viewport height
    //    transitions Deferred { pinned: true } -> Deferred { pinned: false } -> Deferred { pinned: true } -> Settled.
    let mut v2 = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    v2.set_estimate(30.0);
    v2.set_overscan(Some((2.0, 0.0)));
    v2.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);

    v2.select_with(0.0, true, SelectBudget::PinnedFirst(&empty), true);
    v2.commit_mounted();
    assert_eq!(v2.overscan_fill(), OverscanFill::Deferred { pinned: true });

    let off2 = v2.max_offset();
    let shown = std::mem::take(&mut v2.shown);
    v2.select_with(off2, false, SelectBudget::Scroll(&shown), true);
    v2.shown = shown;
    v2.commit_mounted();
    assert_eq!(v2.overscan_fill(), OverscanFill::Deferred { pinned: false });

    // Repin mid-fill: switches back to Deferred { pinned: true } while rows remain above.
    let shown = std::mem::take(&mut v2.shown);
    v2.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v2.shown = shown;
    v2.commit_mounted();
    assert_eq!(v2.range, 79..100);
    assert_eq!(v2.overscan_fill(), OverscanFill::Deferred { pinned: true });

    // Shrink the list so all rows fit in the viewport: settles immediately with no deferred fill.
    v2.set_keys((0..8).map(|i| format!("r{i}")).collect(), 1, None);
    let shown = std::mem::take(&mut v2.shown);
    v2.select_with(0.0, true, SelectBudget::PinnedFill(&shown), true);
    v2.shown = shown;
    v2.commit_mounted();
    assert_eq!(v2.range, 0..8);
    assert_eq!(v2.overscan_fill(), OverscanFill::Settled);
    assert!(!v2.has_deferred_overscan_fill());
    assert!(!v2.needs_window(0.0, true));
}

#[test]
fn settled_unpinned_jump_arms_deferred_overscan_and_fills_completely() {
    let mut v = VirtualList { viewport: 500.0, indexed: true, ..Default::default() };
    v.set_estimate(50.0);
    v.set_keys((0..1000).map(|i| format!("r{i}")).collect(), 0, None);
    v.select(0.0, false, None);
    v.commit_mounted();
    assert_eq!(v.range, 0..30);
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    // Jump from a Settled window to an uncovered offset: SelectBudget::Scroll must arm
    // OverscanFill::Deferred { pinned: false } so idle virtual_fill completes full 2.0 vp overscan.
    let jump = 10_000.0;
    let shown = std::mem::take(&mut v.shown);
    v.select_with(jump, false, SelectBudget::Scroll(&shown), true);
    v.shown = shown;
    v.commit_mounted();
    assert_eq!(v.overscan_fill(), OverscanFill::Deferred { pinned: false });

    let mut frames = 1usize;
    while v.needs_window(jump, false) {
        let shown = std::mem::take(&mut v.shown);
        v.select_with(jump, false, SelectBudget::Scroll(&shown), true);
        v.shown = shown;
        v.commit_mounted();
        frames += 1;
        assert!(frames < 12, "jump fill must finish inside FILL_FRAMES (12), stuck at {:?}", v.range);
    }
    assert_eq!(v.range, 180..230, "settled jump reaches full 2.0 vp overscan in {frames} frames");
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    // Non-row-aligned jump (600 pt viewport, 50 pt rows, offset 10025): two burst passes leave
    // 625 pt buffered per side (> 1.0 vp) with 12 rows still unmounted on each side; continuing
    // fill must still converge to full 2.0 vp overscan (176..237) strictly inside FILL_FRAMES (12).
    let mut non_aligned = VirtualList { viewport: 600.0, indexed: true, ..Default::default() };
    non_aligned.set_estimate(50.0);
    non_aligned.set_keys((0..500).map(|i| format!("r{i}")).collect(), 0, None);
    non_aligned.select(0.0, false, None);
    non_aligned.commit_mounted();
    assert_eq!(non_aligned.overscan_fill(), OverscanFill::Settled);

    let odd_jump = 10_025.0;
    let shown = std::mem::take(&mut non_aligned.shown);
    non_aligned.select_with(odd_jump, false, SelectBudget::Scroll(&shown), true);
    non_aligned.shown = shown;
    non_aligned.commit_mounted();
    assert_eq!(non_aligned.overscan_fill(), OverscanFill::Deferred { pinned: false });

    let mut odd_frames = 1usize;
    while non_aligned.needs_window(odd_jump, false) {
        let shown = std::mem::take(&mut non_aligned.shown);
        non_aligned.select_with(odd_jump, false, SelectBudget::Scroll(&shown), true);
        non_aligned.shown = shown;
        non_aligned.commit_mounted();
        odd_frames += 1;
        assert!(
            odd_frames < 12,
            "non-row-aligned jump must finish inside FILL_FRAMES (12), stuck at {:?}",
            non_aligned.range,
        );
    }
    assert_eq!(
        non_aligned.range,
        176..237,
        "non-row-aligned jump reaches full 2.0 vp overscan in {odd_frames} frames",
    );
    assert_eq!(non_aligned.overscan_fill(), OverscanFill::Settled);
}
