//! Tests for `PERCENT_TAG` definite-cap / min-max preservation and baseline-aware first-in-flow
//! scrollport admission in `validate_boundary_style_and_spine`.

use std::borrow::Cow;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::runtime::commit::remount::boundary_parity_tests::{DT, assert_bit_exact_parity};
use crate::{Cx, El, Env, ScrollSpec, TextStyle};

fn test_list<S: 'static>() -> El {
    col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            300,
            28.0,
            |_: &S, i| Cow::Owned(format!("row-{i}")),
            |_: &S, i| {
                row()
                    .w_full()
                    .h(if i % 2 == 0 { 28.0 } else { 40.0 })
                    .child(text(format!("Item {i}")).font(TextStyle::new(13.0, 400.0)))
            },
        )
}

#[test]
fn percent_sized_spine_and_first_in_flow_scrollport_admit_bounded_remount() {
    #[derive(Clone, Copy)]
    enum Case {
        PercentShellFirstInFlow,
        RowSidebarAppShellFirstInFlow,
    }

    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let vp = col()
            .key("vp")
            .w_full()
            .h_full()
            .min_w_frac(0.0)
            .max_w_frac(1.0)
            .min_h_frac(0.0)
            .max_h_frac(1.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(test_list::<Case>());
        match *case {
            Case::PercentShellFirstInFlow => col().size(400.0, 300.0).child(
                col()
                    .key("shell")
                    .w_full()
                    .h_full()
                    .min_h_frac(0.0)
                    .max_h_frac(1.0)
                    .child(vp),
            ),
            Case::RowSidebarAppShellFirstInFlow => col().size(400.0, 300.0).child(
                row()
                    .key("app-row")
                    .w_full()
                    .h_full()
                    .child(col().key("sidebar").w(100.0).h_full().child(text("Nav")))
                    .child(col().key("main").grow(1.0).min_w(0.0).h_full().child(vp)),
            ),
        }
    }

    for (name, case, wheel_x) in [
        (
            "percent-shell-first-in-flow",
            Case::PercentShellFirstInFlow,
            200.0,
        ),
        (
            "row-sidebar-app-shell-first-in-flow",
            Case::RowSidebarAppShellFirstInFlow,
            250.0,
        ),
    ] {
        let mut rt_cand = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_boundary_style = 0;
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..16 {
            rt_cand.wheel(wheel_x, 150.0, -110.0);
            rt_ref.wheel(wheel_x, 150.0, -110.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (400.0, 300.0),
                1.0,
                &format!("{name} step {step}"),
            );
        }

        assert!(rt_cand.stats.remounts > remounts0, "{name}: must remount");
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand.stats.bounded_remounts > 0,
                "{name}: expected bounded remount, got {:?}",
                rt_cand.stats
            );
            assert_eq!(rt_cand.stats.remount_blocked_boundary_style, 0);
            assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
        }

        // Resizing after bounded remounts must restore authored percentage styles cleanly.
        rt_cand.set_viewport((480.0, 360.0), 1.0);
        rt_ref.set_viewport((480.0, 360.0), 1.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (480.0, 360.0),
            1.0,
            &format!("{name} post-resize"),
        );
    }
}

#[test]
fn percent_cap_exceeding_actual_main_size_still_fails_closed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Parent height is 300.0; header takes 36.0 so `shrunk-pct` actually lays out at 264.0,
        // while `h_full()` resolves to 300.0 (> 264.0). With Overflow::Visible and min-height: auto,
        // CSS Flexbox §4.5 automatic minimum size can still vary with interior MIN_CONTENT.
        col()
            .size(400.0, 300.0)
            .child(row().key("hdr").w_full().h(36.0).child(text("Header")))
            .child(
                col().key("shrunk-pct").w_full().h_full().shrink().child(
                    col()
                        .key("vp")
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(test_list::<()>()),
                ),
            )
    }

    let mut rt_cand = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_boundary_style = 0;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..12 {
        rt_cand.wheel(200.0, 180.0, -110.0);
        rt_ref.wheel(200.0, 180.0, -110.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (400.0, 300.0),
            1.0,
            &format!("shrunk-pct step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0);
    assert_eq!(
        rt_cand.stats.bounded_remounts, 0,
        "PERCENT_TAG exceeding actual main axis must fail closed"
    );
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.remount_blocked_boundary_style > 0,
            "expected BoundaryStyle blocker: {:?}",
            rt_cand.stats
        );
    }
}

#[test]
fn row_ancestor_or_sibling_with_baseline_still_fails_closed() {
    #[derive(Clone, Copy)]
    enum BaselineCase {
        RowParentSiblingSelfBaseline,
        RowGrandparentSiblingSelfBaseline,
        RowAncestorItemsBaseline,
    }

    fn view(case: &BaselineCase, _: &mut Cx<BaselineCase>) -> El {
        let vp = col()
            .key("vp")
            .size(320.0, 300.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(test_list::<BaselineCase>());
        let baseline_sibling = col()
            .key("side")
            .w(80.0)
            .h(40.0)
            .self_baseline()
            .child(text("Side"));
        match *case {
            BaselineCase::RowParentSiblingSelfBaseline => {
                row().size(400.0, 300.0).child(vp).child(baseline_sibling)
            }
            BaselineCase::RowGrandparentSiblingSelfBaseline => row()
                .size(400.0, 300.0)
                .child(col().key("pane").w(320.0).h_full().child(vp))
                .child(baseline_sibling),
            BaselineCase::RowAncestorItemsBaseline => row()
                .size(400.0, 300.0)
                .items_baseline()
                .child(col().key("pane").w(320.0).h_full().child(vp))
                .child(el().key("side").size(80.0, 40.0)),
        }
    }

    for (name, case) in [
        (
            "row-parent-sibling-self-baseline",
            BaselineCase::RowParentSiblingSelfBaseline,
        ),
        (
            "row-grandparent-sibling-self-baseline",
            BaselineCase::RowGrandparentSiblingSelfBaseline,
        ),
        (
            "row-ancestor-items-baseline",
            BaselineCase::RowAncestorItemsBaseline,
        ),
    ] {
        let mut rt_cand = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_boundary_style = 0;
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..12 {
            rt_cand.wheel(160.0, 150.0, -110.0);
            rt_ref.wheel(160.0, 150.0, -110.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (400.0, 300.0),
                1.0,
                &format!("{name} step {step}"),
            );
        }

        assert!(rt_cand.stats.remounts > remounts0, "{name}: must remount");
        assert_eq!(
            rt_cand.stats.bounded_remounts, 0,
            "{name}: baseline-aligned row ancestor/sibling must fail closed"
        );
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand.stats.remount_blocked_boundary_style > 0,
                "{name}: expected BoundaryStyle blocker, got {:?}",
                rt_cand.stats
            );
        }
    }
}

#[test]
fn wide_to_narrow_percent_size_with_small_flex_basis_fails_closed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Initial rows (0..12) are 260 pt wide, forcing `pane`'s Flexbox §4.5 automatic minimum
        // up to its 200 pt `w_frac(0.5)` cap; later rows (12..300) are only 60 pt wide, so
        // scrolling down must shrink `pane` from 200 pt to 60 pt (must fail closed).
        let list = col()
            .key("rows")
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &(), i| Cow::Owned(format!("wn-{i}")),
                |_: &(), i| {
                    let w = if i < 12 { 260.0 } else { 60.0 };
                    row()
                        .w(w)
                        .h(28.0)
                        .child(text(format!("Item {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        row().size(400.0, 300.0).child(
            col()
                .key("pane")
                .w_frac(0.5)
                .flex_basis(20.0)
                .h_full()
                .child(
                    col()
                        .key("vp")
                        .w_full()
                        .h_full()
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(list),
                ),
        )
    }

    let mut rt_cand = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_boundary_style = 0;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..16 {
        rt_cand.wheel(10.0, 150.0, -140.0);
        rt_ref.wheel(10.0, 150.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (400.0, 300.0),
            1.0,
            &format!("wide-to-narrow-pct-basis step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0);
    assert_eq!(
        rt_cand.stats.bounded_remounts, 0,
        "w_frac(0.5).flex_basis(20.0) with min-size: auto must fail closed"
    );
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.remount_blocked_boundary_style > 0,
            "expected BoundaryStyle blocker: {:?}",
            rt_cand.stats
        );
    }
}

#[test]
fn bounded_remount_updates_ancestor_baseline_for_subsequent_items_baseline_rebuild() {
    struct State {
        baseline: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let vp = col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(test_list::<State>());
        let pane = col().key("pane").w(300.0).h_full().child(vp);
        let side = col()
            .key("side")
            .w(100.0)
            .h(40.0)
            .child(text("Side").font(TextStyle::new(13.0, 400.0)));
        let mut root = row().size(400.0, 300.0);
        if s.baseline {
            root = root.items_baseline();
        }
        root.child(pane).child(side)
    }

    let mut rt_cand = Runtime::new(
        State { baseline: false },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        State { baseline: false },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_boundary_style = 0;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..16 {
        rt_cand.wheel(150.0, 150.0, -110.0);
        rt_ref.wheel(150.0, 150.0, -110.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (400.0, 300.0),
            1.0,
            &format!("pre-baseline step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0);
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "expected bounded remount before enabling items_baseline: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_blocked_boundary_style, 0);
    }

    // Now enable `items_baseline()` on the row ancestor without touching `pane`'s own style:
    // `pane`'s cached `first_baseline` must already match the post-scroll full relayout.
    rt_cand.update(|s, tx| {
        tx.instant();
        s.baseline = true;
    });
    rt_ref.update(|s, tx| {
        tx.instant();
        s.baseline = true;
    });
    rt_cand.frame(DT);
    rt_ref.frame(DT);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}
    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (400.0, 300.0),
        1.0,
        "after enabling items_baseline on row ancestor",
    );
}

#[test]
fn validate_interior_subtree_skips_clean_reused_spans_and_catches_entering_hazards() {

    struct State {
        hazard_row: Option<usize>,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let hazard_row = s.hazard_row;
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                28.0,
                |_: &State, i| Cow::Owned(format!("row-{i}")),
                move |_: &State, i| {
                    let mut r = row().w_full().h(28.0).child(
                        text(format!("Line {i:03} content"))
                            .font(TextStyle::new(13.0, 400.0)),
                    );
                    if hazard_row == Some(i) {
                        r = r.child(
                            col()
                                .key("nested-scroll")
                                .size(40.0, 20.0)
                                .scroll(ScrollSpec { stick_bottom: false }),
                        );
                    }
                    r
                },
            );
        col()
            .size(320.0, 220.0)
            .child(
                col()
                    .key("vp")
                    .size(320.0, 220.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
            .child(el().key(format!("tick-{}", s.tick)).size(1.0, 1.0))
    }

    let mut rt_cand = Runtime::new(
        State { hazard_row: Some(45), tick: 0 },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        State { hazard_row: Some(45), tick: 0 },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    if !rt_cand.core().commit.layout.supports_subtree_layout() {
        return;
    }

    // Deferred overscan fill above can already prime `remount_clean_scrollport`; run one regular
    // commit so the first scroll remount performs a full interior scan before the second skips it.
    rt_cand.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt_ref.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    // Scroll until the first bounded remount runs (full interior scan) and then a consecutive
    // second bounded remount runs (skips clean staying subtrees).
    let mut first_visited = None;
    let mut second_visited = None;
    for step in 0..24 {
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(160.0, 110.0, -32.0);
        rt_ref.wheel(160.0, 110.0, -32.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (320.0, 220.0),
            1.0,
            &format!("clean skip step {step}"),
        );
        if rt_cand.stats.bounded_remounts > bounded_before {
            let v = rt_cand.core().commit.memo_reuse.remount_last_interior_visited;
            if first_visited.is_none() {
                first_visited = Some(v);
            } else if second_visited.is_none() {
                second_visited = Some(v);
                break;
            }
        }
    }
    let v1 = first_visited.expect("expected initial bounded remount");
    let v2 = second_visited.expect("expected consecutive bounded remount");
    assert!(
        v2 < v1,
        "consecutive remount must skip staying untouched nodes (first={v1}, second={v2})"
    );

    // Mounted text layouts in the untouched scrollport stay pinned across commits & rest without
    // per-remount `touch_kept_layouts()`.
    rt_cand.rest();
    assert!(
        rt_cand.text.cached_layout_count() > 0,
        "mounted virtual row layouts must remain pinned across rest() without touch_kept_layouts"
    );

    // Scroll down until entering row 45 introduces a nested-scroll interior hazard: must be
    // caught immediately even when staying spans are skipped.
    let blocked_before = rt_cand.stats.remount_cross_boundary_reasons.interior_hazard;
    for step in 0..40 {
        rt_cand.wheel(160.0, 110.0, -48.0);
        rt_ref.wheel(160.0, 110.0, -48.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (320.0, 220.0),
            1.0,
            &format!("hazard enter step {step}"),
        );
        if rt_cand.stats.remount_cross_boundary_reasons.interior_hazard > blocked_before {
            break;
        }
    }
    assert!(
        rt_cand.stats.remount_cross_boundary_reasons.interior_hazard > blocked_before,
        "entering row with nested scroll hazard must still be caught during clean-subtree skip"
    );

    // An intervening full commit invalidates the clean scrollport record so the next remount runs
    // a full interior scan again.
    rt_cand.update(|s, tx| {
        tx.instant();
        s.hazard_row = None;
        s.tick += 1;
    });
    rt_ref.update(|s, tx| {
        tx.instant();
        s.hazard_row = None;
        s.tick += 1;
    });
    rt_cand.frame(DT);
    rt_ref.frame(DT);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let mut post_full_visited = None;
    for _ in 0..16 {
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(160.0, 110.0, 32.0);
        rt_ref.wheel(160.0, 110.0, 32.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        if rt_cand.stats.bounded_remounts > bounded_before {
            post_full_visited = Some(rt_cand.core().commit.memo_reuse.remount_last_interior_visited);
            break;
        }
    }
    let v_after_full = post_full_visited.expect("expected bounded remount after full commit");
    assert!(
        v_after_full > v2,
        "intervening full commit must invalidate clean-scrollport cache (after_full={v_after_full}, skipped={v2})"
    );
}

#[test]
fn retry_aborted_remount_never_publishes_clean_scrollport_and_revalidates_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Large estimated row height (120 pt) with much shorter actual rows (20 pt) from row 12 on:
        // jumping deep into the list triggers `measure_virtuals` -> `RemountOutcome::Retry`.
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                120.0,
                |_: &(), i| Cow::Owned(format!("row-{i}")),
                |_: &(), i| {
                    let h = if i < 12 { 40.0 } else { 20.0 };
                    row().w_full().h(h).child(
                        text(format!("Row {i:03}")).font(TextStyle::new(13.0, 400.0)),
                    )
                },
            );
        col().size(320.0, 240.0).child(
            col()
                .key("vp")
                .size(320.0, 240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut rt_cand = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    if !rt_cand.core().commit.layout.supports_subtree_layout() {
        return;
    }

    // Seed a valid accepted clean scrollport record via a small scroll first.
    for _ in 0..8 {
        rt_cand.wheel(160.0, 120.0, -40.0);
        rt_ref.wheel(160.0, 120.0, -40.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        if rt_cand.core().commit.memo_reuse.remount_clean_scrollport.is_some() {
            break;
        }
    }

    // Jump deep into the short-row zone where `virtual_rows` estimates under-fill the viewport,
    // causing `apply_remount_plan` to abort with `RemountOutcome::Retry`.
    let scroll_id = rt_cand
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("vp"))
        .expect("scrollport")
        .id;
    let mut saw_retry = false;
    for target_y in [2400.0_f64, 4800.0, 7200.0] {
        rt_cand.core_mut().scroll.scrolls.get_mut(&scroll_id).unwrap().offset = target_y;
        rt_ref.core_mut().scroll.scrolls.get_mut(&scroll_id).unwrap().offset = target_y;
        let (core, app) = rt_cand.split_mut();
        let (m, text) = core.measurement(&app, true);
        let outcome = m.remount_virtuals(
            text,
            crate::runtime::commit::remount::RemountBoundaryEnv::default(),
            false,
        );
        if matches!(outcome, crate::runtime::commit::remount::RemountOutcome::Retry) {
            let (ref_core, ref_app) = rt_ref.split_mut();
            let (ref_m, ref_text) = ref_core.measurement(&ref_app, true);
            let ref_outcome = ref_m.remount_virtuals(
                ref_text,
                crate::runtime::commit::remount::RemountBoundaryEnv::default(),
                false,
            );
            assert!(matches!(
                ref_outcome,
                crate::runtime::commit::remount::RemountOutcome::Retry
            ));
            saw_retry = true;
            assert!(
                rt_cand.core().commit.memo_reuse.remount_clean_scrollport.is_none(),
                "Retry-aborted remount must never publish or retain a clean scrollport record"
            );
            break;
        }
        rt_cand.frame(DT);
        rt_ref.frame(DT);
    }
    assert!(saw_retry, "expected short-vs-estimated rows jump to trigger RemountOutcome::Retry");

    // Completing the frame after Retry settles cleanly with bit-exact parity.
    rt_cand.invalidate();
    rt_ref.invalidate();
    rt_cand.frame(DT);
    rt_ref.frame(DT);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}
    assert_bit_exact_parity(&rt_cand, &rt_ref, (320.0, 240.0), 1.0, "post-retry parity");
}

#[test]
fn contained_pin_inside_unclipped_relative_row_admits_bounded_remount_and_escaping_rejects() {
    use rune_layout::prelude::{CompactStyle, Position, Style};

    fn pinned_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                32.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    // Unclipped default `Position::Relative` row with `.pin(...)` badges.
                    row()
                        .w_full()
                        .h(32.0)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                        .child(
                            el().key("badge")
                                .pin(None, Some(4.0), Some(8.0), None)
                                .size(16.0, 16.0),
                        )
                        .child(
                            el().key("overhang")
                                .pin(None, None, Some(0.0), Some(-6.0))
                                .size(24.0, 10.0),
                        )
                },
            );
        col().size(400.0, 300.0).child(
            col()
                .key("vp")
                .size(400.0, 300.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
    }

    let mut rt_cand = Runtime::new((), pinned_view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), pinned_view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_interior_hazard = 0;
    for step in 0..16 {
        rt_cand.wheel(200.0, 150.0, -110.0);
        rt_ref.wheel(200.0, 150.0, -110.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (400.0, 300.0),
            1.0,
            &format!("unclipped-relative-pin step {step}"),
        );
    }
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "contained .pin() inside unclipped Position::Relative row must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_blocked_interior_hazard, 0);
    }

    // Conversely, when every ancestor up to and including `new_scroll_idx` is `Position::Static`,
    // the containing block escapes above `new_scroll_idx` and `validate_interior_node` must reject.
    fn make_static(mut e: El) -> El {
        let mut st = Style::from(&e.style);
        st.position = Position::Static;
        e.style = CompactStyle::from(st);
        e
    }
    fn escaping_view(_: &(), _: &mut Cx<()>) -> El {
        let inner_row = make_static(
            row().key("static-row").w_full().h(32.0).child(
                el().key("escaping-pin")
                    .pin(Some(4.0), Some(4.0), None, None)
                    .size(16.0, 16.0),
            ),
        );
        let vp = make_static(
            col()
                .key("vp")
                .size(400.0, 300.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(inner_row),
        );
        col().size(400.0, 300.0).child(vp)
    }

    let mut rt_esc = Runtime::new((), escaping_view, (400.0, 300.0), Env::new(true, 1.0));
    rt_esc.frame(0.0);
    let core = rt_esc.core();
    let vp_idx = core
        .tree
        .find_slot(|n| n.key.as_deref() == Some("vp"))
        .expect("vp");
    let pin_idx = core
        .tree
        .find_slot(|n| n.key.as_deref() == Some("escaping-pin"))
        .expect("escaping-pin");
    assert_eq!(
        super::validate_interior_node(
            &core.commit.layout,
            &core.tree,
            vp_idx,
            core.tree.node(pin_idx),
        ),
        Err(super::RemountBoundaryBlocker::InteriorHazard),
        "Position::Absolute escaping above static scrollport must still be rejected"
    );
}

#[test]
fn interior_scroll_x_admits_bounded_remount_while_y_and_xy_stay_blocked() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let chips = row()
            .key("chips")
            .w_full()
            .h(36.0)
            .scroll_x()
            .children((0..12).map(|i| {
                el().key(format!("chip-{i}"))
                    .size(80.0, 28.0)
                    .child(text(format!("Chip {i}")).font(TextStyle::new(12.0, 400.0)))
            }));
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                28.0,
                |_: &(), i| Cow::Owned(format!("row-{i}")),
                |_: &(), i| {
                    let mut r = row()
                        .w_full()
                        .h(if i % 2 == 0 { 28.0 } else { 40.0 })
                        .child(text(format!("Item {i}")).font(TextStyle::new(13.0, 400.0)));
                    if i == 25 {
                        r = r.child(row().key("row-strip").size(120.0, 24.0).scroll_x().children(
                            (0..4).map(|j| el().key(format!("pill-{j}")).size(60.0, 20.0)),
                        ));
                    }
                    r
                },
            );
        col().size(400.0, 300.0).child(
            col()
                .key("vp")
                .size(400.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children([chips, list]),
        )
    }

    let mut rt_cand = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    // Scroll the sibling horizontal chip row first so it carries a non-zero horizontal offset.
    for _ in 0..6 {
        rt_cand.wheel_xy(200.0, 18.0, -80.0, 0.0);
        rt_ref.wheel_xy(200.0, 18.0, -80.0, 0.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
    }
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}
    assert_bit_exact_parity(&rt_cand, &rt_ref, (400.0, 300.0), 1.0, "after chips scroll_x");

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons.interior_hazard = 0;
    let blocked_before = rt_cand.stats.remount_boundary_blocked_total();
    for step in 0..20 {
        rt_cand.wheel(200.0, 180.0, -110.0);
        rt_ref.wheel(200.0, 180.0, -110.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(&rt_cand, &rt_ref, (400.0, 300.0), 1.0, &format!("scroll_x step {step}"));
    }
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "sibling/row scroll_x must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.interior_hazard, 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), blocked_before);
    }

    fn axes_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("vp")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children([
                    row().key("sx").size(100.0, 20.0).scroll_x(),
                    col().key("sy").size(100.0, 20.0).scroll(ScrollSpec { stick_bottom: false }),
                    col().key("sxy").size(100.0, 20.0).scroll_xy(),
                ]),
        )
    }
    let mut rt_axes = Runtime::new((), axes_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_axes.frame(0.0);
    let core = rt_axes.core();
    let slot = |k| core.tree.find_slot(|n| n.key.as_deref() == Some(k)).expect(k);
    let vp = slot("vp");
    let check = |k| super::validate_interior_node(&core.commit.layout, &core.tree, vp, core.tree.node(slot(k)));
    let blocked = Err(super::RemountBoundaryBlocker::CrossBoundary(
        super::CrossBoundarySubreason::InteriorHazard,
    ));
    assert_eq!(check("sx"), Ok(()));
    assert_eq!(check("sy"), blocked);
    assert_eq!(check("sxy"), blocked);
}
