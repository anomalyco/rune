//! End-to-end tests for [`SelectBudget::UnpinnedFirst`] and unified [`OverscanFill`] on
//! scrolled-up tab switches (`tx.settle_keep_scroll()`, `edge == 0.0`, `.no_scroll_anchor()`, and
//! `scroll_key_to` jump coverage).

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo};

fn visible_rows<S: 'static>(rt: &Runtime<S>, tab: usize) -> Vec<(String, [f32; 4])> {
    let prefix = format!("t{tab}-r");
    rt.elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&prefix)) && e.visible[3] > 0.0)
        .map(|e| (e.key.unwrap(), e.rect))
        .collect()
}

#[test]
fn unpinned_settle_keep_scroll_and_scroll_key_to_defer_overscan_without_frame0_rebuild() {
    struct Tabs {
        tab: usize,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.25)
            .virtual_rows(
                100,
                ROW_H,
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, i| {
                    let built = built.clone();
                    memo(format!("t{tab}-r{i}"), 0u32, move || {
                        built.borrow_mut().push((tab, i));
                        el().w_full().h(ROW_H).fill(Color::WHITE)
                    })
                },
            );
        // Keep each tab's scroll viewport mounted (`.hidden(tab != t)`) while unmounting the
        // inactive tab's virtual list so Tab 0 parks its heights and returns with its unpinned
        // scroll offset intact instead of resetting to a fresh bottom-pinned viewport.
        let mut vp0 = col()
            .key("scroll-0")
            .size(300.0, VIEW_H)
            .hidden(tab != 0)
            .scroll(ScrollSpec { stick_bottom: true });
        let mut vp1 = col()
            .key("scroll-1")
            .size(300.0, VIEW_H)
            .hidden(tab != 1)
            .scroll(ScrollSpec { stick_bottom: true });
        if tab == 0 {
            vp0 = vp0.child(list);
        } else {
            vp1 = vp1.child(list);
        }
        col().key("tabs").size(300.0, VIEW_H).child(vp0).child(vp1)
    }

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        Tabs {
            tab: 0,
            built: built.clone(),
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Scroll Tab 0 mid-history so row 40 sits at y = 30 pt (unpinned).
    rt.update(|_, tx| tx.scroll_key_to("t0-r40", 30.0));
    while rt.frame(1.0 / 120.0) {}
    let path0 = "tabs/scroll-0/rows-0";
    let (_, pinned0) = {
        let v = &rt.core().commit.virtuals[path0];
        rt.core()
            .tree
            .virtual_window_offset(rt.core().geom(), &rt.core().scroll.scrolls, &rt.core().motion, path0, v)
    };
    assert!(
        !pinned0,
        "Tab 0 must be scrolled up (unpinned) before switching away"
    );

    // Switch to Tab 1 (bottom-pinned), parking Tab 0's heights.
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    while rt.frame(1.0 / 120.0) {}

    // 1. Return to scrolled-up Tab 0 with `tx.settle_keep_scroll()` + `tx.scroll_key_to("t0-r40", 30.0)`:
    //    `scroll_to_offsets` must NOT run a synchronous Frame-0 `commit_virtual_scroll` Rebuild
    //    while Frame 0's `UnpinnedFirst` rows already cover the landing destination.
    built.borrow_mut().clear();
    let rebuilds_before_switch = rt.stats.rebuilds;
    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle_keep_scroll();
        tx.scroll_key_to("t0-r40", 30.0);
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.stats.rebuilds,
        rebuilds_before_switch + 1,
        "covered scroll_key_to must not trigger a second synchronous Frame-0 Rebuild",
    );
    let (pinned_r1, range_r1, uncovered_r1, needs_r1, deferred_r1) = {
        let v = &rt.core().commit.virtuals[path0];
        let (off, pin) = rt
            .core()
            .tree
            .virtual_window_offset(rt.core().geom(), &rt.core().scroll.scrolls, &rt.core().motion, path0, v);
        (
            pin,
            v.range.clone(),
            v.viewport_uncovered(off, pin),
            v.needs_window(off, pin),
            v.has_deferred_overscan_fill(),
        )
    };
    let vis_f1 = visible_rows(&rt, 0);
    assert!(!pinned_r1, "Tab 0 stays unpinned on return");
    assert!(
        !uncovered_r1,
        "Frame 0 must cover 100% of the visible viewport"
    );
    assert!(
        deferred_r1,
        "Frame 0 arms OverscanFill::Deferred for unpinned overscan"
    );
    assert!(
        range_r1.len() <= 13,
        "Frame 0 defers offscreen ±0.5 vp overscan on scrolled-up tab switch: mounted {range_r1:?}",
    );
    assert!(
        needs_r1 && anim_f1,
        "deferred unpinned overscan must schedule virtual_fill Frame 1"
    );

    // Frame 1 hydrates ±0.5 vp overscan via Remount (zero view rebuilds, 0 px scroll jump) and settles.
    let rebuilds_before_fill = rt.stats.rebuilds;
    let remounts_before_fill = rt.stats.remounts;
    let anim_f2 = rt.frame(1.0 / 120.0);
    let (range_r2, deferred_r2) = {
        let v = &rt.core().commit.virtuals[path0];
        (v.range.clone(), v.has_deferred_overscan_fill())
    };
    let vis_f2 = visible_rows(&rt, 0);
    assert_eq!(
        rt.stats.rebuilds, rebuilds_before_fill,
        "overscan hydration stays on Remount"
    );
    assert!(
        rt.stats.remounts > remounts_before_fill,
        "Frame 1 runs a virtual Remount"
    );
    assert!(
        range_r2.len() > range_r1.len(),
        "Frame 1 expanded overscan: {range_r1:?} -> {range_r2:?}"
    );
    assert!(
        !deferred_r2 && !anim_f2,
        "unpinned tab switch settles idle once ±0.5 vp overscan is filled"
    );
    assert_eq!(vis_f1.len(), vis_f2.len());
    for ((k1, r1), (k2, r2)) in vis_f1.iter().zip(&vis_f2) {
        assert_eq!(k1, k2);
        assert!(
            (r1[1] - r2[1]).abs() < 1e-3,
            "0 px scroll jump on {k1}: {} vs {}",
            r1[1],
            r2[1]
        );
    }

    // 2. Switching to Tab 1 then returning to Tab 0 with a far-away `scroll_key_to("t0-r5", 30.0)`
    //    whose destination is NOT covered by the initial offset MUST still run `commit_virtual_scroll`
    //    synchronously on Frame 0 so the viewport never blanks.
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    while rt.frame(1.0 / 120.0) {}

    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle_keep_scroll();
        tx.scroll_key_to("t0-r5", 30.0);
    });
    rt.frame(1.0 / 120.0);
    let (uncovered_jump, r5_y) = {
        let v = &rt.core().commit.virtuals[path0];
        let (off, pin) = rt
            .core()
            .tree
            .virtual_window_offset(rt.core().geom(), &rt.core().scroll.scrolls, &rt.core().motion, path0, v);
        let y = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("t0-r5"))
            .map(|e| e.rect[1]);
        (v.viewport_uncovered(off, pin), y)
    };
    assert!(
        !uncovered_jump,
        "uncovered far jump must still cover viewport on Frame 0"
    );
    assert!(
        r5_y.is_some_and(|y| (y - 30.0).abs() <= 0.5),
        "far jump mounted t0-r5 at y = 30 pt on Frame 0 (got {r5_y:?})",
    );
}

#[test]
fn unpinned_zero_edge_fills_via_overscan_fill_and_no_scroll_anchor_skips_unpinned_first() {
    struct State {
        tab: usize,
        no_anchor: bool,
    }

    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let mut list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.0);
        if s.no_anchor {
            list = list.no_scroll_anchor();
        }
        let list = list.virtual_rows(
            100,
            ROW_H,
            move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
            move |_: &State, _| el().w_full().h(ROW_H).fill(Color::WHITE),
        );
        let mut vp0 = col()
            .key("scroll-0")
            .size(300.0, VIEW_H)
            .hidden(tab != 0)
            .scroll(ScrollSpec { stick_bottom: true });
        let mut vp1 = col()
            .key("scroll-1")
            .size(300.0, VIEW_H)
            .hidden(tab != 1)
            .scroll(ScrollSpec { stick_bottom: true });
        if tab == 0 {
            vp0 = vp0.child(list);
        } else {
            vp1 = vp1.child(list);
        }
        col().key("tabs").size(300.0, VIEW_H).child(vp0).child(vp1)
    }

    // 1. Anchored unpinned list with `virtual_overscan(0.5, 0.0)` (`edge == 0.0`):
    //    OverscanFill::Deferred still wakes Frame 1 via `needs_window` and hydrates ±0.5 vp.
    let mut rt = Runtime::new(
        State {
            tab: 0,
            no_anchor: false,
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    rt.update(|_, tx| tx.scroll_key_to("t0-r40", 30.0));
    while rt.frame(1.0 / 120.0) {}
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    while rt.frame(1.0 / 120.0) {}

    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle_keep_scroll();
        tx.scroll_key_to("t0-r40", 30.0);
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let path0 = "tabs/scroll-0/rows-0";
    let range_f1 = rt.core().commit.virtuals[path0].range.clone();
    assert!(
        range_f1.len() <= 13,
        "edge == 0.0 Frame 0 defers overscan: {range_f1:?}"
    );
    assert!(
        anim_f1,
        "OverscanFill::Deferred must wake Frame 1 even when edge == 0.0"
    );

    let anim_f2 = rt.frame(1.0 / 120.0);
    let range_f2 = rt.core().commit.virtuals[path0].range.clone();
    assert!(
        range_f2.len() > range_f1.len(),
        "Frame 1 hydrates ±0.5 vp overscan: {range_f1:?} -> {range_f2:?}"
    );
    assert!(!anim_f2, "settles idle after hydrating overscan");

    // 2. `.no_scroll_anchor()` unpinned list bypasses `SelectBudget::UnpinnedFirst` so Frame 0
    //    mounts full ±0.5 vp overscan immediately with zero Frame-1 above-viewport jump risk.
    let mut rt_na = Runtime::new(
        State {
            tab: 0,
            no_anchor: true,
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt_na.frame(0.0);
    while rt_na.frame(1.0 / 120.0) {}
    rt_na.update(|_, tx| tx.scroll_key_to("t0-r40", 30.0));
    while rt_na.frame(1.0 / 120.0) {}
    rt_na.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    while rt_na.frame(1.0 / 120.0) {}

    rt_na.update(|s, tx| {
        s.tab = 0;
        tx.settle_keep_scroll();
        tx.scroll_key_to("t0-r40", 30.0);
    });
    let anim_na = rt_na.frame(1.0 / 120.0);
    let range_na = rt_na.core().commit.virtuals[path0].range.clone();
    assert!(
        range_na.len() >= 18,
        "no_scroll_anchor list must mount full ±0.5 vp overscan on Frame 0: {range_na:?}",
    );
    assert!(!rt_na.core().commit.virtuals[path0].has_deferred_overscan_fill());
    assert!(
        !anim_na,
        "no_scroll_anchor scrolled-up settle finishes on Frame 0"
    );
}

#[test]
fn fresh_unpinned_instant_open_and_retry_stay_bounded_on_frame1_and_hydrate_via_remount() {
    struct App {
        open: bool,
        estimate: f32,
        actual: f32,
        built: Rc<RefCell<Vec<usize>>>,
    }

    const COUNT: usize = 300;
    const VIEW_H: f32 = 300.0;

    fn view(s: &App, _: &mut Cx<App>) -> El {
        if !s.open {
            return col().key("closed").size(300.0, VIEW_H);
        }
        let built = s.built.clone();
        let actual = s.actual;
        // Default 2.0x overscan would mount 3.0 viewports (900 pt = 45 rows at 20 pt) on Pass::Retry
        // if retry dropped to SelectBudget::None.
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                s.estimate,
                |_: &App, i| Cow::Owned(format!("r{i}")),
                move |_: &App, i| {
                    let built = built.clone();
                    memo(format!("r{i}"), 0u32, move || {
                        built.borrow_mut().push(i);
                        el().w_full().h(actual).fill(Color::WHITE)
                    })
                },
            );
        col()
            .key("scroll")
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    // 1. Fresh unpinned Commit::Instant open (estimate == actual == 20 pt, 15 visible rows):
    //    Frame 1 mounts visible (0..15) + 1 guard row (0..16), NOT 1.5 vp (23 rows) or 3.0 vp (45 rows).
    let built_exact = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            open: false,
            estimate: 20.0,
            actual: 20.0,
            built: built_exact.clone(),
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    built_exact.borrow_mut().clear();
    rt.update(|s, tx| {
        s.open = true;
        tx.instant();
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let path = "scroll/rows";
    let (range_f1, uncovered_f1, deferred_f1) = {
        let v = &rt.core().commit.virtuals[path];
        let (off, pin) = rt
            .core()
            .tree
            .virtual_window_offset(rt.core().geom(), &rt.core().scroll.scrolls, &rt.core().motion, path, v);
        (
            v.range.clone(),
            v.viewport_uncovered(off, pin),
            v.has_deferred_overscan_fill(),
        )
    };
    assert!(!uncovered_f1, "Frame 1 covers 100% of the visible viewport");
    assert!(deferred_f1 && anim_f1, "Frame 1 defers offscreen overscan");
    assert_eq!(
        range_f1,
        0..16,
        "Commit::Instant fresh open mounts 15 visible + 1 guard row, got {range_f1:?}",
    );

    let rebuilds_after_f1 = rt.stats.rebuilds;
    while rt.frame(1.0 / 120.0) || rt.wake_deadline().is_some() {}
    assert_eq!(
        rt.stats.rebuilds, rebuilds_after_f1,
        "deferred overscan hydrates strictly via Remount",
    );
    assert_eq!(
        rt.core().commit.virtuals[path].range,
        0..27,
        "settled window reaches full 1.75 vp (27 rows)",
    );

    // 2. Fresh unpinned Commit::Instant open that triggers Pass::Retry (estimate 60 pt vs actual
    //    20 pt): Pass 1 mounts 0..6 (120 pt < 300 pt) -> Pass::Retry runs and STILL stays tightly
    //    bounded to visible + guard (~16 rows), NOT full 3.0 vp (45 rows)!
    let built_retry = Rc::new(RefCell::new(Vec::new()));
    let mut rt_retry = Runtime::new(
        App {
            open: false,
            estimate: 60.0,
            actual: 20.0,
            built: built_retry.clone(),
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt_retry.frame(0.0);
    built_retry.borrow_mut().clear();
    rt_retry.update(|s, tx| {
        s.open = true;
        tx.instant();
    });
    let anim_retry_f1 = rt_retry.frame(1.0 / 120.0);
    let (range_retry_f1, uncovered_retry_f1, deferred_retry_f1) = {
        let v = &rt_retry.core().commit.virtuals[path];
        let (off, pin) = rt_retry
            .core()
            .tree
            .virtual_window_offset(rt_retry.core().geom(), &rt_retry.core().scroll.scrolls, &rt_retry.core().motion, path, v);
        (
            v.range.clone(),
            v.viewport_uncovered(off, pin),
            v.has_deferred_overscan_fill(),
        )
    };
    assert!(
        !uncovered_retry_f1,
        "Pass::Retry on fresh open must still cover 100% of the visible viewport",
    );
    assert!(
        range_retry_f1.len() <= 20,
        "Pass::Retry on fresh open must stay bounded near viewport+guard instead of 45-row 2.0x overscan: {range_retry_f1:?}",
    );
    assert!(
        deferred_retry_f1 && anim_retry_f1,
        "Pass::Retry defers offscreen overscan for subsequent Remount frames",
    );
    let rebuilds_retry_f1 = rt_retry.stats.rebuilds;
    for _ in 0..64 {
        if rt_retry.frame(1.0 / 120.0) {
            continue;
        }
        let Some(due) = rt_retry.wake_deadline() else {
            break;
        };
        rt_retry.frame((due - rt_retry.clock).max(1.0 / 120.0));
    }
    assert_eq!(
        rt_retry.stats.rebuilds, rebuilds_retry_f1,
        "post-retry overscan hydration stays on Remount",
    );
    assert_eq!(
        rt_retry.core().commit.virtuals[path].range,
        0..27,
        "settled post-retry window reaches full 1.75 vp overscan",
    );
}

#[test]
fn fresh_virtual_rows_extreme_overestimate_converges_without_forcing_all_rows() {
    struct App {
        passes: Rc<std::cell::Cell<usize>>,
        built: Rc<RefCell<Vec<usize>>>,
    }

    const TOTAL: usize = 500;
    const VIEW_H: f32 = 600.0;
    const ESTIMATE: f32 = 400.0;
    const ACTUAL: f32 = 20.0;

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let passes = s.passes.clone();
        let built = s.built.clone();
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                TOTAL,
                ESTIMATE,
                |_: &App, i| Cow::Owned(format!("r{i}")),
                move |_: &App, i| {
                    if i == 0 {
                        passes.set(passes.get() + 1);
                    }
                    let built = built.clone();
                    memo(format!("r{i}"), 0u32, move || {
                        built.borrow_mut().push(i);
                        el().w_full().h(ACTUAL).fill(Color::WHITE)
                    })
                },
            );
        col()
            .key("scroll")
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let passes = Rc::new(std::cell::Cell::new(0));
    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            passes: passes.clone(),
            built: built.clone(),
        },
        view,
        (300.0, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let path = "scroll/rows";
    let (range, uncovered) = {
        let v = &rt.core().commit.virtuals[path];
        let (off, pin) = rt
            .core()
            .tree
            .virtual_window_offset(rt.core().geom(), &rt.core().scroll.scrolls, &rt.core().motion, path, v);
        (v.range.clone(), v.viewport_uncovered(off, pin))
    };
    assert!(!uncovered, "viewport must be 100% covered on Frame 1");
    assert!(
        passes.get() <= 4,
        "20x overestimate must converge in <= 4 passes instead of hitting Pass::Forced, took {}",
        passes.get(),
    );
    assert!(
        range.len() < 60 && built.borrow().len() < 60,
        "must NEVER mount all {TOTAL} rows: range={range:?} built={}",
        built.borrow().len(),
    );
    assert!(
        range.len() >= 30,
        "must mount at least the 30 visible 20 pt rows for a 600 pt viewport: {range:?}",
    );
}

#[test]
fn unpinned_deferred_fill_hydrates_full_overscan_within_eight_frames() {
    const COUNT: usize = 120;
    const VIEW_H: f32 = 180.0;
    const ROW_H: f32 = 32.0;

    fn view(overscan: &Option<(f32, f32)>, _: &mut Cx<Option<(f32, f32)>>) -> El {
        let mut list = col().key("rows").w_full().growth(GrowthSpec::default());
        if let Some((ov, edge)) = *overscan {
            list = list.virtual_overscan(ov, edge);
        }
        let list = list.virtual_rows(
            COUNT,
            ROW_H,
            |_: &Option<(f32, f32)>, i| Cow::Owned(format!("r{i}")),
            |_: &Option<(f32, f32)>, _| el().w_full().h(ROW_H).fill(Color::WHITE),
        );
        col()
            .key("scroll")
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let drain_fill = |rt: &mut Runtime<Option<(f32, f32)>>, initial_frames: usize, allow_idle_wait: bool, label: &str| {
        let path = "scroll/rows";
        let rebuilds_before = rt.stats.rebuilds;
        let remounts_before = rt.stats.remounts;
        let mut frames = initial_frames;
        loop {
            let animating = rt.frame(1.0 / 120.0);
            frames += 1;
            assert!(
                frames <= 8,
                "{label} must settle within 8 frames (including terminal frame), stuck at {:?}",
                rt.core().commit.virtuals[path].range,
            );
            if !animating {
                if allow_idle_wait && let Some(due) = rt.wake_deadline() {
                    let wake_anim = rt.frame((due - rt.clock).max(1.0 / 120.0));
                    frames += 1;
                    if wake_anim || rt.wake_deadline().is_some() {
                        continue;
                    }
                }
                break;
            }
        }
        assert!(!rt.core().commit.virtuals[path].has_deferred_overscan_fill(), "{label}: cleared deferred fill");
        assert!(rt.wake_deadline().is_none(), "{label}: settled without arming a resume timer");
        assert_eq!(rt.stats.rebuilds, rebuilds_before, "{label}: overscan hydration stays on Remount");
        assert!(rt.stats.remounts > remounts_before, "{label}: overscan hydration runs Remount commits");
    };

    let path = "scroll/rows";
    let mut rt = Runtime::new(None, view, (300.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().commit.virtuals[path].range, 0..7);
    assert!(rt.core().commit.virtuals[path].has_deferred_overscan_fill());
    drain_fill(&mut rt, 0, true, "fresh default unpinned fill");
    assert_eq!(rt.core().commit.virtuals[path].range, 0..10);

    // Mid-list jump: continuing fill finishes full ±0.75 vp overscan (55..70) via Remount.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 1920.0);
        false
    });
    let anim_jump = rt.frame(1.0 / 120.0);
    assert!(anim_jump && rt.core().commit.virtuals[path].has_deferred_overscan_fill());
    drain_fill(&mut rt, 1, true, "unpinned jump fill");
    assert_eq!(rt.core().commit.virtuals[path].range, 55..70);

    // Maximum configured overscan (8.0 vp) scales the fill budget so hydration still completes
    // within <= 8 total frames without hitting FILL_FRAMES (12) / State::Waiting.
    let mut rt_wide = Runtime::new(Some((8.0, 7.5)), view, (300.0, VIEW_H), Env::new(true, 1.0));
    rt_wide.frame(0.0);
    assert_eq!(rt_wide.core().commit.virtuals[path].range, 0..7);
    assert!(rt_wide.core().commit.virtuals[path].has_deferred_overscan_fill());
    drain_fill(&mut rt_wide, 0, false, "max 8.0 vp overscan fill");
    assert_eq!(rt_wide.core().commit.virtuals[path].range, 0..51);
}
