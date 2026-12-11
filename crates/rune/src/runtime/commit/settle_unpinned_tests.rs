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
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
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
    let path0 = "scroll-0/rows-0";
    let (_, pinned0) = {
        let v = &rt.core().commit.virtuals[path0];
        rt.core()
            .tree
            .virtual_window_offset(&rt.core().scroll.scrolls, v)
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
            .virtual_window_offset(&rt.core().scroll.scrolls, v);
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
            .virtual_window_offset(&rt.core().scroll.scrolls, v);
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
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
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
    let path0 = "scroll-0/rows-0";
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
