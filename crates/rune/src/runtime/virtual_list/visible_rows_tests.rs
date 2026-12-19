//! Headless `Runtime` tests for `El::on_fully_visible_rows`, `El::on_visible_rows_detail`,
//! `El::visible_rows_inset`, and automatic pre-paint `sticky_top` occlusion cover (#6187).

use std::borrow::Cow;
use std::ops::Range;

use super::*;
use crate::{
    GrowthSpec, ScrollSpec, VisibleRows, VisibleRowsDetailHandler, VisibleRowsHandler, col, el,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    assert!(
        (0..240).any(|_| !rt.frame(1.0 / 60.0)),
        "virtual list runtime must settle within 240 frames"
    );
}

#[test]
fn el_and_node_sizes_unchanged_on_64bit() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
        assert!(
            std::mem::size_of::<crate::el::Handlers>() <= 128,
            "Handlers must stay compact (<= 128 bytes)"
        );
    }
    assert_eq!(
        std::mem::size_of::<VisibleRowsDetailHandler>(),
        std::mem::size_of::<VisibleRowsHandler>()
    );
}

#[test]
fn partial_top_and_bottom_edge_rows_excluded_from_fully_visible_while_kept_in_overlapping() {
    struct S {
        legacy: Range<usize>,
        fully: Range<usize>,
        detail: VisibleRows,
        full_calls: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        50,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut S, r| {
                        s.legacy = r;
                        false
                    })
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.fully = r;
                        s.full_calls += 1;
                        false
                    })
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { legacy: 0..0, fully: 0..0, detail: VisibleRows::default(), full_calls: 0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // Viewport [0, 200], 56 pt rows: rows 0..3 fit wholly ([0, 168]), row 3 ([168, 224]) straddles bottom.
    assert_eq!(rt.state.legacy, 0..4);
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 0..3);
    assert_eq!(rt.state.fully, 0..3);

    let commits0 = rt.stats.commits;

    // Scroll down 4 pt -> [4, 204]: row 0 clipped 4 pt at top, row 3 clipped 20 pt at bottom.
    rt.wheel(150.0, 100.0, -4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..4);
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 1..3);
    assert_eq!(rt.state.fully, 1..3);
    assert_eq!(rt.stats.commits, commits0, "returning false skips extra view commits");

    // Scroll down 20 pt more -> [24, 224]: rows 1, 2, 3 wholly in view; row 0 clipped at top.
    rt.wheel(150.0, 100.0, -20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..4);
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 1..4);
    assert_eq!(rt.state.fully, 1..4);

    // Scroll down 1 pt -> [25, 225]: row 4 ([224, 280]) shows a 1 pt sliver at bottom.
    let calls_before = rt.state.full_calls;
    rt.wheel(150.0, 100.0, -1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..5);
    assert_eq!(rt.state.detail.overlapping, 0..5);
    assert_eq!(rt.state.detail.fully_visible, 1..4, "1 pt sliver must not enter fully_visible");
    assert_eq!(rt.state.fully, 1..4);
    assert_eq!(rt.state.full_calls, calls_before, "unchanged fully_visible does not re-fire");
}

#[test]
fn sticky_top_header_excludes_occluded_rows_until_scrolled_clear() {
    struct S {
        legacy: Range<usize>,
        fully: Range<usize>,
        detail: VisibleRows,
    }

    // 200 pt viewport with a 32 pt sticky_top(0.0) sibling header above 56 pt virtual rows.
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("hdr").w_full().h(32.0).sticky_top(0.0))
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        50,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut S, r| {
                        s.legacy = r;
                        false
                    })
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.fully = r;
                        false
                    })
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { legacy: 0..0, fully: 0..0, detail: VisibleRows::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // At scroll = 0: header occupies [0, 32], list starts at y = 32; rows 0..3 occupy [32, 200].
    assert_eq!(rt.state.detail.overlapping, 0..3);
    assert_eq!(rt.state.detail.fully_visible, 0..3);
    assert_eq!(rt.state.fully, 0..3);

    // Scroll down 52 pt: header sticks at [0, 32], row 0 draws at [-20, 36] (4 pt past header),
    // rows 1..3 draw wholly inside [36, 148], row 3 draws at [148, 204] (clipped at bottom).
    rt.wheel(150.0, 100.0, -52.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..4, "legacy on_visible_rows keeps un-inset overlapping semantics");
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 1..3);
    assert_eq!(rt.state.fully, 1..3);

    // Scroll 4 pt further (scroll = 56): row 0 draws at [-24, 32], wholly tucked behind header;
    // rows 1, 2, 3 draw at [32, 200] clear below the stuck header.
    rt.wheel(150.0, 100.0, -4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..4, "legacy on_visible_rows stays backwards-compatible");
    assert_eq!(rt.state.detail.overlapping, 1..4);
    assert_eq!(rt.state.detail.fully_visible, 1..4);
    assert_eq!(rt.state.fully, 1..4);
}

#[test]
fn virtual_sticky_headers_exclude_rows_hidden_behind_stuck_section_header() {
    struct S {
        detail: VisibleRows,
        fully: Range<usize>,
    }

    // Row 0 and row 25 are 32 pt sticky section headers; items are 56 pt rows.
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        50,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, i| {
                            if i == 0 || i == 25 {
                                el().w_full().h(32.0).sticky_top(0.0)
                            } else {
                                el().w_full().h(56.0)
                            }
                        },
                    )
                    .virtual_sticky_headers([0, 25])
                    .virtual_rows_version(0u32)
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.fully = r;
                        false
                    })
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { detail: VisibleRows::default(), fully: 0..0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // At scroll = 0: header row 0 ([0, 32]) is unstuck; rows 0..4 fit exactly in [0, 200].
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 0..4);

    // Scroll 52 pt: row 0 sticks at [0, 32]; row 1 ([32, 88]) sits at [-20, 36] (4 pt past header);
    // rows 2, 3 sit wholly clear; row 4 ([200, 256]) sits at [148, 204] (4 pt clipped at bottom).
    rt.wheel(150.0, 100.0, -52.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.detail.overlapping, 1..5);
    assert_eq!(rt.state.detail.fully_visible, 2..4);
    assert_eq!(rt.state.fully, 2..4);

    // Scroll 4 pt more (scroll = 56): row 1 is completely behind stuck header row 0; rows 2..5 clear.
    rt.wheel(150.0, 100.0, -4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.detail.overlapping, 2..5);
    assert_eq!(rt.state.detail.fully_visible, 2..5);
    assert_eq!(rt.state.fully, 2..5);
}

#[test]
fn custom_visible_rows_inset_applies_without_double_counting_sticky_header() {
    #[derive(Default)]
    struct S {
        detail: VisibleRows,
        sticky_detail: VisibleRows,
    }

    // Custom leading (32 pt) + trailing (24 pt) inset with no sticky header -> band [32, 176].
    fn view_inset_only(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .visible_rows_inset(32.0, 24.0)
                    .visible_rows_inset(f32::NAN, 10.0)
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view_inset_only, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // Effective band [32, 176]: row 0 ([0, 56]) straddles top inset 32, rows 1..3 ([56, 168]) fit
    // wholly inside, row 3 ([168, 224]) straddles bottom inset 176.
    assert_eq!(rt.state.detail.overlapping, 0..4);
    assert_eq!(rt.state.detail.fully_visible, 1..3);

    rt.wheel(150.0, 100.0, -56.0);
    rt.frame(1.0 / 60.0);
    // Effective band [88, 232]: row 1 ([56, 112]) straddles 88, rows 2..4 ([112, 224]) fit wholly,
    // row 4 ([224, 280]) straddles 232.
    assert_eq!(rt.state.detail.overlapping, 1..5);
    assert_eq!(rt.state.detail.fully_visible, 2..4);

    // Pairing visible_rows_inset(32.0, 0.0) with a 32 pt sticky_top(0.0) header uses max(32, 32) = 32.
    fn view_with_sticky(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("hdr").w_full().h(32.0).sticky_top(0.0))
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .visible_rows_inset(32.0, 0.0)
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.sticky_detail = d;
                        false
                    }),
            )
    }

    let mut rt2 = Runtime::new(S::default(), view_with_sticky, (300.0, 200.0), Env::new(true, 1.0));
    rt2.set_wheel_glide(false);
    settle(&mut rt2);
    rt2.wheel(150.0, 100.0, -56.0);
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.state.sticky_detail.overlapping, 1..4);
    assert_eq!(rt2.state.sticky_detail.fully_visible, 1..4);
}

#[test]
fn tall_row_larger_than_viewport_reports_empty_fully_visible_without_spurious_repeats() {
    #[derive(Default)]
    struct S {
        detail: VisibleRows,
        full_reports: Vec<Range<usize>>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        10,
                        200.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(200.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.full_reports.push(r);
                        false
                    })
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    settle(&mut rt);

    assert_eq!(rt.state.detail, VisibleRows { overlapping: 0..1, fully_visible: 0..0 });
    assert_eq!(rt.state.full_reports, [0..0]);

    // Scrolling within the same tall row keeps fully_visible empty and does not re-fire.
    rt.wheel(150.0, 60.0, -20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.detail, VisibleRows { overlapping: 0..1, fully_visible: 0..0 });
    assert_eq!(rt.state.full_reports, [0..0]);
}

#[test]
fn stick_bottom_list_with_sticky_top_header_excludes_occluded_top_row() {
    #[derive(Default)]
    struct S {
        detail: VisibleRows,
    }

    // Reverse-scrolling (stick_bottom) list of 20 x 56 pt rows under a 32 pt sticky_top header.
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(el().key("hdr").w_full().h(32.0).sticky_top(0.0))
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        20,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // Pinned at bottom (scroll = 32 + 1120 - 200 = 952): row 16 ([896, 952]) sits wholly under
    // the 32 pt stuck header, while rows 17..20 ([952, 1120]) sit wholly clear in [32, 200].
    assert_eq!(rt.state.detail.overlapping, 17..20);
    assert_eq!(rt.state.detail.fully_visible, 17..20);

    // Scroll up 4 pt (scroll = 948): row 16 peeks 4 pt past header, row 19 clipped 4 pt at bottom.
    rt.wheel(150.0, 100.0, 4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.detail.overlapping, 16..20);
    assert_eq!(rt.state.detail.fully_visible, 17..19);
}

#[test]
fn erased_handlers_wire_on_fully_visible_rows_and_on_visible_rows_detail() {
    struct S {
        fully: Range<usize>,
        detail: VisibleRows,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let on_full = VisibleRowsHandler::new(|s: &mut S, r| {
            s.fully = r;
            false
        });
        let on_detail = VisibleRowsDetailHandler::new(|s: &mut S, d| {
            s.detail = d;
            false
        });
        assert!(format!("{on_detail:?}").contains("VisibleRowsDetailHandler"));
        assert!(on_detail.ptr_eq(&on_detail.clone()));
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        20,
                        56.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(56.0),
                    )
                    .virtual_rows_version(0u32)
                    .visible_rows_inset(32.0, 0.0)
                    .on_fully_visible_rows_handler(on_full)
                    .on_visible_rows_detail_handler(on_detail),
            )
    }

    let mut rt = Runtime::new(
        S { fully: 0..0, detail: VisibleRows::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.fully, 1..3);
    assert_eq!(rt.state.detail, VisibleRows { overlapping: 0..4, fully_visible: 1..3 });
}

#[test]
fn top_overscroll_excludes_bottom_clipped_row_from_fully_visible() {
    struct S {
        legacy: Range<usize>,
        fully: Range<usize>,
        detail: VisibleRows,
    }

    // Two 50 pt rows ([0, 50] and [50, 100]) inside a 100 pt viewport.
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        2,
                        50.0,
                        |_: &S, i| Cow::Owned(format!("r{i}")),
                        |_: &S, _| el().w_full().h(50.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_visible_rows(|s: &mut S, r| {
                        s.legacy = r;
                        false
                    })
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.fully = r;
                        false
                    })
                    .on_visible_rows_detail(|s: &mut S, d| {
                        s.detail = d;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { legacy: 0..0, fully: 0..0, detail: VisibleRows::default() },
        view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // At scroll = 0.0, viewport [0, 100] wholly contains both 50 pt rows.
    assert_eq!(rt.state.legacy, 0..2);
    assert_eq!(rt.state.fully, 0..2);
    assert_eq!(rt.state.detail, VisibleRows { overlapping: 0..2, fully_visible: 0..2 });

    // Top rubber-band overscroll of -20 pt shifts the viewport to content [-20, 80]:
    // row 0 ([0, 50]) stays wholly visible while row 1 ([50, 100]) is clipped at 80.
    let scroll_id = rt.node("scroll").expect("scroll node").id;
    let rows_path = rt.node("scroll/rows").expect("rows node").path.as_str().to_owned();
    assert_eq!(
        rt.core().commit.virtuals[rows_path.as_str()]
            .visible_rows_with_inset(-20.0, false, 0.0, 0.0),
        VisibleRows { overlapping: 0..2, fully_visible: 0..1 },
        "visible_rows_with_inset must preserve negative overscroll when checking containment"
    );

    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = -20.0;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.legacy, 0..2, "legacy on_visible_rows stays backwards-compatible");
    assert_eq!(rt.state.fully, 0..1, "only row 0 is wholly inside [-20, 80]");
    assert_eq!(
        rt.state.detail,
        VisibleRows { overlapping: 0..2, fully_visible: 0..1 },
        "detail reports row 1 as overlapping but clipped out of fully_visible"
    );

    // Once the viewport returns to 0.0 on the following frame, both rows are fully visible again.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fully, 0..2);
    assert_eq!(rt.state.detail, VisibleRows { overlapping: 0..2, fully_visible: 0..2 });
}

#[test]
fn multi_depth_virtual_sticky_headers_report_cumulative_stuck_inset() {
    struct S {
        custom_start: f32,
        detail: VisibleRows,
        fully: Range<usize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                40.0,
                |_: &S, i| Cow::Owned(format!("r{i}")),
                |_: &S, i| {
                    let h = match i {
                        0 | 30 => 30.0,
                        1 | 15 => 24.0,
                        2 => 20.0,
                        _ => 40.0,
                    };
                    el().w_full().h(h)
                },
            )
            .virtual_sticky_header_levels([(0, 0), (1, 1), (2, 2), (15, 1), (30, 0)])
            .virtual_rows_version(0u32)
            .on_fully_visible_rows(|s: &mut S, r| {
                s.fully = r;
                false
            })
            .on_visible_rows_detail(|s: &mut S, d| {
                s.detail = d;
                false
            });
        if s.custom_start > 0.0 {
            list = list.visible_rows_inset(s.custom_start, 0.0);
        }
        col()
            .key("scroll")
            .size(300.0, 234.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let mut rt = Runtime::new(
        S { custom_start: 0.0, detail: VisibleRows::default(), fully: 0..0 },
        view,
        (300.0, 234.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // At scroll = 0: unstuck; r0..r7 ([0, 234]) fit exactly.
    assert_eq!(rt.state.detail.overlapping, 0..7);
    assert_eq!(rt.state.detail.fully_visible, 0..7);

    // Scroll to 80: 3-level stack r0(30) + r1(24) + r2(20) = 74 pt leading cover.
    // Inset visible band is [80 + 74, 314] = [154, 314], matching r5..r9 exactly.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 80.0));
    settle(&mut rt);
    assert_eq!(rt.state.detail.overlapping, 5..9);
    assert_eq!(rt.state.detail.fully_visible, 5..9);
    assert_eq!(rt.state.fully, 5..9);

    // Scroll to 64: inset band [138, 298]; r4 ([114, 154]) and r8 ([274, 314]) are partial.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 64.0));
    settle(&mut rt);
    assert_eq!(rt.state.detail.overlapping, 4..9);
    assert_eq!(rt.state.detail.fully_visible, 5..8);
    assert_eq!(rt.state.fully, 5..8);

    // Scroll to 564 (inside r0 > r15, 2-level stack = 30 + 24 = 54 pt cover).
    // Inset band is [564 + 54, 798] = [618, 798]; r16 ([578, 618]) is behind stack,
    // r17..r21 ([618, 778]) are wholly clear, r21 ([778, 818]) is partially visible.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 564.0));
    settle(&mut rt);
    assert_eq!(rt.state.detail.overlapping, 17..22);
    assert_eq!(rt.state.detail.fully_visible, 17..21);
    assert_eq!(rt.state.fully, 17..21);

    // Custom visible_rows_inset combines via max with cumulative 74 pt stack without double-counting.
    rt.update(|s, tx| {
        s.custom_start = 50.0;
        tx.scroll_to_instant("scroll", 0.0, 80.0);
    });
    settle(&mut rt);
    assert_eq!(rt.state.detail.fully_visible, 5..9, "max(74, 50) = 74");

    rt.update(|s, _| s.custom_start = 114.0);
    settle(&mut rt);
    assert_eq!(rt.state.detail.fully_visible, 6..9, "max(74, 114) = 114 excludes r5");
}
