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
        list.pinned_headers = match (start, step % 3) {
            (s, 0) if s > 0 => PinnedHeaders::one(0),
            (s, 1) if s > 1 => PinnedHeaders::two(0, 1),
            _ => PinnedHeaders::EMPTY,
        };
        let expected: HashSet<RowKey> = list.mounted_indices().map(|i| list.keys[i].clone()).collect();
        list.commit_mounted();
        assert_eq!(list.shown, expected);
        assert_eq!(list.mounted, Some(Mounted::of(&list)));

        let before = crate::tooling::test_alloc::allocs();
        list.commit_mounted();
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0, "unchanged window allocates nothing");
    }
    list.range = 0..0;
    list.pinned_headers.clear();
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
    assert_eq!(v.range, 0..18);
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    // Jump from a Settled window to an uncovered offset: SelectBudget::Scroll must arm
    // OverscanFill::Deferred { pinned: false } so idle virtual_fill completes full 0.75 vp overscan.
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
    assert_eq!(v.range, 192..218, "settled jump reaches full 0.75 vp overscan in {frames} frames");
    assert_eq!(v.overscan_fill(), OverscanFill::Settled);

    // Non-row-aligned jump (600 pt viewport, 50 pt rows, offset 10025): continuing
    // fill must converge to full 0.75 vp overscan (191..222) strictly inside FILL_FRAMES (12).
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
        191..222,
        "non-row-aligned jump reaches full 0.75 vp overscan in {odd_frames} frames",
    );
    assert_eq!(non_aligned.overscan_fill(), OverscanFill::Settled);
}

#[test]
fn virtual_fill_modes_match_repro_lazy_rests_and_eager_fills_in_one_frame() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");

    struct State {
        fill: VirtualFill,
        keys: Vec<String>,
        est: f32,
        row_h: f32,
        overscan: Option<(f32, f32)>,
        no_anchor: bool,
        stick_bottom: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(s.fill)
            .virtual_rows(
                s.keys.len(),
                s.est,
                |s: &State, i| Cow::Borrowed(s.keys[i].as_str()),
                |s: &State, _| el().w_full().h(s.row_h).fill(Color::WHITE),
            );
        if let Some((ov, edge)) = s.overscan {
            list = list.virtual_overscan(ov, edge);
        }
        if s.no_anchor {
            list = list.no_scroll_anchor();
        }
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
            .child(list)
    }

    let keys40 = || (0..40).map(|i| format!("r{i}")).collect::<Vec<_>>();
    let path = "scroll/rows";

    // 1. Default Budgeted on 1280x800, 40 x 58 pt rows: schedules follow-up VIRTUAL_FILL frames.
    let mut rt_b = Runtime::new(
        State {
            fill: VirtualFill::Budgeted,
            keys: keys40(),
            est: 58.0,
            row_h: 58.0,
            overscan: None,
            no_anchor: false,
            stick_bottom: false,
        },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(rt_b.frame(1.0 / 60.0), "Budgeted schedules follow-up fill frames");
    assert_ne!(rt_b.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    assert_eq!(rt_b.commit.virtuals()[path].range, 0..15);
    let mut follow_ups = 0usize;
    while rt_b.frame(1.0 / 60.0) || rt_b.wake_deadline().is_some() {
        follow_ups += 1;
        assert!(follow_ups < 30, "Budgeted fill must finish promptly");
    }
    assert!(follow_ups >= 1, "Budgeted takes follow-up fill frames");
    assert_eq!(rt_b.commit.virtuals()[path].range, 0..25);
    assert_eq!(rt_b.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);

    // 2. Lazy on 1280x800, 40 x 58 pt rows: mounts viewport + 0.05 vp guard (0..15) and rests in 1 frame.
    let mut rt_l = Runtime::new(
        State {
            fill: VirtualFill::Lazy,
            keys: keys40(),
            est: 58.0,
            row_h: 58.0,
            overscan: None,
            no_anchor: false,
            stick_bottom: false,
        },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(!rt_l.frame(1.0 / 60.0), "Lazy rests after 1 frame with zero idle fill frames");
    assert_eq!(rt_l.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    assert_eq!(rt_l.commit.virtuals()[path].range, 0..15);

    // A later scroll/input frame tops up overscan within budget while still resting afterwards.
    rt_l.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 58.0));
    assert!(!rt_l.frame(1.0 / 60.0), "Lazy scroll top-up schedules no idle fill frames");
    assert_eq!(rt_l.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    let topped = rt_l.commit.virtuals()[path].range.clone();
    assert!(topped.end > 15 && topped.end < 40, "Lazy tops up overscan within budget: {topped:?}");

    // Lazy with explicit overscan/edge commits forward at `edge` without idle fill frames.
    let mut rt_edge = Runtime::new(
        State {
            fill: VirtualFill::Lazy,
            keys: (0..80).map(|i| format!("r{i}")).collect(),
            est: 58.0,
            row_h: 58.0,
            overscan: Some((0.5, 0.25)),
            no_anchor: false,
            stick_bottom: false,
        },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(!rt_edge.frame(1.0 / 60.0));
    assert_eq!(rt_edge.commit.virtuals()[path].range, 0..15);
    // Top up to full 0.5 vp overscan (~21 rows) on one scroll frame, then scroll past `edge` (200 pt).
    rt_edge.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 10.0));
    assert!(!rt_edge.frame(1.0 / 60.0));
    let settled_end = rt_edge.commit.virtuals()[path].range.end;
    assert!(settled_end >= 21, "Lazy reaches 0.5 vp overscan after top-up: {settled_end}");
    rt_edge.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 300.0));
    assert!(!rt_edge.frame(1.0 / 60.0));
    assert_eq!(rt_edge.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    assert!(
        rt_edge.commit.virtuals()[path].range.end > settled_end,
        "Lazy commits forward at edge: {:?} vs {settled_end}",
        rt_edge.commit.virtuals()[path].range,
    );

    // Lazy + no_scroll_anchor filter list mounts viewport + guard on Frame 0 AND on replaced_view()
    // even when a former offscreen guard row ("r14") moves into the filtered viewport.
    let mut rt_filter = Runtime::new(
        State {
            fill: VirtualFill::Lazy,
            keys: keys40(),
            est: 58.0,
            row_h: 58.0,
            overscan: None,
            no_anchor: true,
            stick_bottom: false,
        },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(!rt_filter.frame(1.0 / 60.0));
    assert_eq!(rt_filter.commit.virtuals()[path].range, 0..15);
    rt_filter.update(|s, tx| {
        tx.instant();
        let mut filtered = Vec::with_capacity(40);
        filtered.push("r14".to_owned());
        for i in 1..40 {
            filtered.push(format!("filtered-{i}"));
        }
        s.keys = filtered;
    });
    assert!(!rt_filter.frame(1.0 / 60.0));
    assert_eq!(rt_filter.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    assert_eq!(
        rt_filter.commit.virtuals()[path].range,
        0..15,
        "replaced_view on Lazy filter list must not dump full 2.0 vp overscan",
    );

    // Bottom-pinned Lazy mounts viewport + 0.05 vp guard on Frame 0 and rests in 1 frame.
    let mut rt_pin = Runtime::new(
        State {
            fill: VirtualFill::Lazy,
            keys: keys40(),
            est: 58.0,
            row_h: 58.0,
            overscan: None,
            no_anchor: false,
            stick_bottom: true,
        },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(!rt_pin.frame(1.0 / 60.0));
    assert_eq!(rt_pin.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    assert_eq!(rt_pin.commit.virtuals()[path].range, 25..40);

    // 3. Eager mounts all 40 rows in 1 frame and rests (normal and 3x overestimated height).
    for est in [58.0, 174.0] {
        let mut rt_e = Runtime::new(
            State {
                fill: VirtualFill::Eager,
                keys: keys40(),
                est,
                row_h: 58.0,
                overscan: None,
                no_anchor: false,
                stick_bottom: false,
            },
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        assert!(!rt_e.frame(1.0 / 60.0), "Eager (est={est}) rests after 1 frame");
        assert_eq!(rt_e.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        let eager_range = rt_e.commit.virtuals()[path].range.clone();
        let want_end = if est == 58.0 { 25..=25 } else { 25..=27 };
        assert!(
            eager_range.start == 0 && want_end.contains(&eager_range.end),
            "Eager (est={est}) mounts full target window in 1 frame: {eager_range:?}",
        );
    }
}

#[test]
fn virtual_fill_mixed_lazy_and_budgeted_drains_cleanly_to_idle() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

    struct Mixed;

    fn view(_: &Mixed, _: &mut Cx<Mixed>) -> El {
        let lazy_list = col()
            .key("lazy-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(VirtualFill::Lazy)
            .virtual_rows(
                200,
                58.0,
                |_: &Mixed, i| Cow::Owned(format!("l-{i}")),
                |_: &Mixed, _| el().w_full().h(58.0).fill(Color::WHITE),
            );
        let budgeted_list = col()
            .key("budgeted-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.25)
            .virtual_fill(VirtualFill::Budgeted)
            .virtual_rows(
                40,
                58.0,
                |_: &Mixed, i| Cow::Owned(format!("b-{i}")),
                |_: &Mixed, _| el().w_full().h(58.0).fill(Color::WHITE),
            );
        row().key("root").w_full().h_full().children([
            col()
                .key("lazy-scroll")
                .w(640.0)
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(lazy_list),
            col()
                .key("budgeted-scroll")
                .w(640.0)
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(budgeted_list),
        ])
    }

    let mut rt = Runtime::new(Mixed, view, (1280.0, 800.0), Env::new(true, 1.0));
    assert!(rt.frame(1.0 / 60.0), "Budgeted sibling schedules fill frames");
    assert_ne!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);

    let mut steps = 0usize;
    while rt.frame(1.0 / 60.0) {
        steps += 1;
        assert!(steps < 20, "Mixed window must drain to idle without Lazy stalling Fill");
    }
    assert_eq!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    let budgeted = &rt.commit.virtuals()["root/budgeted-scroll/budgeted-rows"];
    let lazy = &rt.commit.virtuals()["root/lazy-scroll/lazy-rows"];
    assert!(!budgeted.has_deferred_overscan_fill(), "Budgeted sibling finished filling");
    assert!(budgeted.range.end >= 21, "Budgeted sibling filled 0.5 vp overscan: {:?}", budgeted.range);
    assert!(
        lazy.has_deferred_overscan_fill() && lazy.range.end < 42,
        "Lazy sibling stopped once Budgeted went idle instead of filling full 2.0 vp: {:?}",
        lazy.range,
    );
}

#[test]
fn virtual_fill_dynamic_transitions_work_plain_and_inside_memo_and_region() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, col, el, memo, region};

    #[derive(Clone, Copy)]
    enum Wrapper {
        Plain,
        Memo,
        Region,
    }

    struct State {
        wrapper: Wrapper,
        fill: Tracked<VirtualFill>,
        generation: Tracked<u32>,
    }

    fn build_list(fill: VirtualFill, generation: u32) -> El {
        col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(fill)
            .virtual_rows(
                40,
                58.0,
                move |_: &State, i| Cow::Owned(format!("g{generation}-r{i}")),
                |_: &State, _| el().w_full().h(58.0).fill(Color::WHITE),
            )
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = match s.wrapper {
            Wrapper::Plain => build_list(*s.fill, *s.generation),
            Wrapper::Memo => {
                let (fill, generation) = (*s.fill, *s.generation);
                memo("rows", (fill, generation), move || build_list(fill, generation))
            }
            Wrapper::Region => region("rows", || build_list(*s.fill, *s.generation)),
        };
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let path = "scroll/rows";
    for wrapper in [Wrapper::Plain, Wrapper::Memo, Wrapper::Region] {
        let mut rt = Runtime::new(
            State {
                wrapper,
                fill: Tracked::new(VirtualFill::Lazy),
                generation: Tracked::new(0),
            },
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );

        // Start Lazy -> mounts 0..15 and rests.
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.commit.virtuals()[path].range, 0..15);

        // Lazy -> Budgeted: resumes fill (either drawing immediately or scheduling the idle tail
        // wake once the immediate 0.5 vp band is mounted) and drains to 0..25.
        rt.update(|s, _| *s.fill = VirtualFill::Budgeted);
        let animating = rt.frame(1.0 / 60.0);
        if animating {
            assert_ne!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        } else {
            assert!(rt.wake_deadline().is_some(), "expected idle tail fill wake after Lazy -> Budgeted");
        }
        let mut steps = 0usize;
        while rt.frame(1.0 / 60.0) || rt.wake_deadline().is_some() {
            steps += 1;
            assert!(steps < 30);
        }
        assert_eq!(rt.commit.virtuals()[path].range, 0..25);

        // Fresh Budgeted list mid-fill -> switch to Lazy: stops scheduling fill frames immediately.
        rt.update(|s, tx| { tx.instant(); *s.generation += 1; });
        assert!(rt.frame(1.0 / 60.0));
        assert_eq!(rt.commit.virtuals()[path].range, 0..15);
        rt.update(|s, tx| { tx.instant(); *s.fill = VirtualFill::Lazy; });
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        assert!(rt.commit.virtuals()[path].range.end < 40);

        // Lazy -> Eager: fills full target window in one commit and rests.
        rt.update(|s, tx| { tx.instant(); *s.fill = VirtualFill::Eager; });
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        assert_eq!(rt.commit.virtuals()[path].range, 0..25);

        // Eager -> Lazy + replaced keys: mounts viewport + guard (0..15) and rests.
        rt.update(|s, tx| {
            tx.instant();
            *s.fill = VirtualFill::Lazy;
            *s.generation += 1;
        });
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        assert_eq!(rt.commit.virtuals()[path].range, 0..15);
    }
}

#[test]
fn virtual_fill_eager_long_overestimated_list_stays_virtualized_and_rests_in_one_frame() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct LongEager {
        count: usize,
        est: f32,
        row_h: f32,
    }

    fn view(s: &LongEager, _: &mut Cx<LongEager>) -> El {
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_fill(VirtualFill::Eager)
                    .virtual_rows(
                        s.count,
                        s.est,
                        |_: &LongEager, i| Cow::Owned(format!("r{i}")),
                        |s: &LongEager, _| el().w_full().h(s.row_h).fill(Color::WHITE),
                    ),
            )
    }

    // 500 rows with 3x overestimate (174 pt est vs 58 pt actual) on 800 pt viewport:
    // target window is 3.0 vp = 2400 pt (~42 rows). Must converge without hitting Pass::Forced
    // (which would mount all 500 rows) and rest after 1 frame.
    let mut rt = Runtime::new(
        LongEager { count: 500, est: 174.0, row_h: 58.0 },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(1.0 / 60.0), "Long overestimated Eager list must rest after 1 frame");
    assert_eq!(rt.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
    let range = rt.commit.virtuals()["scroll/rows"].range.clone();
    assert!(
        range.start == 0 && range.end >= 25 && range.end < 100,
        "Long overestimated Eager list must stay virtualized at target overscan (~25 rows, never all 500): {range:?}",
    );
}

#[test]
fn virtual_fill_overestimated_eager_sibling_never_breaks_lazy_or_budgeted_sibling_budget() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

    struct Siblings {
        with_budgeted: bool,
        progressive_thin: bool,
    }

    fn view(s: &Siblings, _: &mut Cx<Siblings>) -> El {
        let progressive = s.progressive_thin;
        let eager_list = col()
            .key("eager-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(VirtualFill::Eager)
            .virtual_rows(
                500,
                174.0,
                |_: &Siblings, i| Cow::Owned(format!("e-{i}")),
                move |_: &Siblings, i| {
                    // Progressive thinning forces extra measurement passes even with undershoot
                    // projection, verifying sibling isolation past pass 4.
                    let h = if progressive {
                        match i {
                            0..=4 => 174.0,
                            5..=13 => 110.0,
                            14..=19 => 40.0,
                            20..=23 => 20.0,
                            24..=31 => 12.0,
                            _ => 50.0,
                        }
                    } else {
                        58.0
                    };
                    el().w_full().h(h).fill(Color::WHITE)
                },
            );
        let lazy_list = col()
            .key("lazy-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_fill(VirtualFill::Lazy)
            .virtual_rows(
                200,
                58.0,
                |_: &Siblings, i| Cow::Owned(format!("l-{i}")),
                |_: &Siblings, _| el().w_full().h(58.0).fill(Color::WHITE),
            );
        let mut root = row().key("root").w_full().h_full().children([
            col()
                .key("eager-scroll")
                .w(400.0)
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(eager_list),
            col()
                .key("lazy-scroll")
                .w(400.0)
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(lazy_list),
        ]);
        if s.with_budgeted {
            let budgeted_list = col()
                .key("budgeted-rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_overscan(0.5, 0.25)
                .virtual_fill(VirtualFill::Budgeted)
                .virtual_rows(
                    200,
                    58.0,
                    |_: &Siblings, i| Cow::Owned(format!("b-{i}")),
                    |_: &Siblings, _| el().w_full().h(58.0).fill(Color::WHITE),
                );
            root = root.child(
                col()
                    .key("budgeted-scroll")
                    .w(400.0)
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(budgeted_list),
            );
        }
        root
    }

    for progressive_thin in [false, true] {
        // 1. Eager + Lazy only: rests after Frame 0, Lazy mounts only viewport + 0.05 vp guard (0..15).
        let mut rt_el = Runtime::new(
            Siblings { with_budgeted: false, progressive_thin },
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        assert!(
            !rt_el.frame(1.0 / 60.0),
            "Eager + Lazy (progressive_thin={progressive_thin}) must rest after 1 frame",
        );
        assert_eq!(rt_el.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        let eager_r = rt_el.commit.virtuals()["root/eager-scroll/eager-rows"].range.clone();
        let lazy_r = rt_el.commit.virtuals()["root/lazy-scroll/lazy-rows"].range.clone();
        assert!(eager_r.end < 200, "Eager sibling stays virtualized: {eager_r:?}");
        assert_eq!(
            lazy_r,
            0..15,
            "Lazy sibling must mount only viewport + 0.05 vp guard on Frame 0 (progressive_thin={progressive_thin})",
        );

        // 2. Eager + Lazy + Budgeted: on Frame 0, BOTH Lazy and Budgeted keep 0..15 budget;
        //    then Budgeted drains to idle while Lazy stops with unmounted overscan remaining.
        let mut rt_all = Runtime::new(
            Siblings { with_budgeted: true, progressive_thin },
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        assert!(rt_all.frame(1.0 / 60.0), "Budgeted sibling schedules follow-up fill");
        assert_eq!(
            rt_all.commit.virtuals()["root/lazy-scroll/lazy-rows"].range,
            0..15,
            "Lazy sibling keeps viewport + guard on Frame 0 alongside Eager + Budgeted",
        );
        assert_eq!(
            rt_all.commit.virtuals()["root/budgeted-scroll/budgeted-rows"].range,
            0..15,
            "Budgeted sibling keeps viewport + guard on Frame 0 alongside Eager",
        );
        let mut steps = 0usize;
        while rt_all.frame(1.0 / 60.0) {
            steps += 1;
            assert!(steps < 20, "Mixed Eager+Lazy+Budgeted must drain cleanly to idle");
        }
        assert_eq!(rt_all.core().anim_sources() & AnimSource::VIRTUAL_FILL, 0);
        assert!(!rt_all.commit.virtuals()["root/budgeted-scroll/budgeted-rows"].has_deferred_overscan_fill());
        assert!(rt_all.commit.virtuals()["root/lazy-scroll/lazy-rows"].range.end < 42);
    }
}
