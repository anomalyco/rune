//! Fail-closed fallback, concrete blocker counter, font-epoch/DPI transition, and multi-pass
//! layout telemetry tests for `CommitKind::Remount` `LayoutBoundary`.

use std::borrow::Cow;
use std::rc::Rc;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::{Align, Color, Cx, El, Env, Live, ScrollSpec, Side, TextStyle, VirtualItems};

use super::boundary_parity_tests::{DT, assert_bit_exact_parity};

#[test]
fn flex_sized_scrollports_admit_while_intrinsic_parent_and_baseline_fail_closed_with_exact_parity()
{
    #[derive(Clone, Copy)]
    enum IneligibleStyle {
        FlexGrowScrollport,
        FlexShrinkScrollport,
        PercentWidthScrollport,
        IntrinsicAutoHeightParent,
        FirstInFlowWithoutHeader,
        ItemsBaselineAncestor,
    }

    fn view(mode: &IneligibleStyle, _: &mut Cx<IneligibleStyle>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &IneligibleStyle, i| Cow::Owned(format!("r-{i}")),
                |_: &IneligibleStyle, i| {
                    row()
                        .w_full()
                        .h(if i % 2 == 0 { 28.0 } else { 40.0 })
                        .child(text(format!("Item {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let hdr = row().key("hdr").size(400.0, 36.0).child(text("Header"));
        match *mode {
            IneligibleStyle::FlexGrowScrollport => col().size(400.0, 300.0).child(hdr).child(
                col()
                    .key("vp")
                    .w(400.0)
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            ),
            IneligibleStyle::FlexShrinkScrollport => col().size(400.0, 300.0).child(hdr).child(
                col()
                    .key("vp")
                    .size(400.0, 264.0)
                    .shrink()
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            ),
            IneligibleStyle::PercentWidthScrollport => col().size(400.0, 300.0).child(hdr).child(
                col()
                    .key("vp")
                    .w_full()
                    .h(264.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            ),
            IneligibleStyle::IntrinsicAutoHeightParent => {
                col().size(400.0, 300.0).child(hdr).child(
                    col().key("intrinsic-wrap").w(400.0).child(
                        col()
                            .key("vp")
                            .size(400.0, 220.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(list),
                    ),
                )
            }
            IneligibleStyle::FirstInFlowWithoutHeader => col().size(400.0, 300.0).child(
                col()
                    .key("vp")
                    .size(400.0, 300.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            ),
            IneligibleStyle::ItemsBaselineAncestor => col().size(400.0, 300.0).child(
                row()
                    .key("base-anc")
                    .size(400.0, 300.0)
                    .items_baseline()
                    .child(el().key("lead").size(80.0, 40.0))
                    .child(
                        col()
                            .key("vp")
                            .size(320.0, 260.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(list),
                    ),
            ),
        }
    }

    for (name, mode, expect_bounded) in [
        ("flex-grow", IneligibleStyle::FlexGrowScrollport, true),
        ("flex-shrink", IneligibleStyle::FlexShrinkScrollport, true),
        (
            "percent-width",
            IneligibleStyle::PercentWidthScrollport,
            true,
        ),
        (
            "intrinsic-parent",
            IneligibleStyle::IntrinsicAutoHeightParent,
            false,
        ),
        (
            "first-in-flow-no-baseline",
            IneligibleStyle::FirstInFlowWithoutHeader,
            true,
        ),
        (
            "items-baseline-ancestor",
            IneligibleStyle::ItemsBaselineAncestor,
            false,
        ),
    ] {
        let mut rt_cand = Runtime::new(mode, view, (400.0, 300.0), Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(mode, view, (400.0, 300.0), Env::new(true, 1.0));
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_boundary_style = 0;
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..16 {
            rt_cand.wheel(240.0, 180.0, -110.0);
            rt_ref.wheel(240.0, 180.0, -110.0);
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

        assert!(
            rt_cand.stats.remounts > remounts0,
            "{name}: must still take Remount"
        );
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            if expect_bounded {
                assert!(
                    rt_cand.stats.bounded_remounts > 0,
                    "{name}: expected bounded remount, got {:?}",
                    rt_cand.stats
                );
                assert_eq!(rt_cand.stats.remount_blocked_boundary_style, 0);
                assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
            } else {
                assert_eq!(
                    rt_cand.stats.bounded_remounts, 0,
                    "{name}: must fail closed"
                );
                assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_full"));
                assert_eq!(
                    rt_cand.stats.layout_placed_nodes,
                    rt_cand.stats.layout_total_nodes
                );
                assert!(
                    rt_cand.stats.remount_blocked_boundary_style > 0,
                    "{name}: {:?}",
                    rt_cand.stats
                );
            }
        }

        // Resizing after bounded flex remounts must restore authored flex styles cleanly.
        if expect_bounded {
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
}

#[test]
fn interior_sticky_and_pinned_children_match_full_layout_with_exact_parity() {
    #[derive(Clone, Copy)]
    enum InteriorCase {
        VirtualStickyHeaders,
        StickyTopChild,
        UnclippedInteriorAbsoluteChild,
        ClippedInteriorAbsoluteBadge,
    }

    fn view(case: &InteriorCase, _: &mut Cx<InteriorCase>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                30.0,
                |_: &InteriorCase, i| Cow::Owned(format!("r-{i}")),
                |case: &InteriorCase, i| match *case {
                    InteriorCase::UnclippedInteriorAbsoluteChild if i % 5 == 0 => row()
                        .w_full()
                        .h(30.0)
                        .child(text(format!("Row {i}")))
                        .child(
                            el().key("esc")
                                .pin(Some(-16.0), Some(-8.0), None, None)
                                .size(72.0, 20.0)
                                .fill(Color::WHITE),
                        ),
                    InteriorCase::ClippedInteriorAbsoluteBadge if i % 5 == 0 => row()
                        .w_full()
                        .h(30.0)
                        .clip_soft(0.0)
                        .child(text(format!("Row {i}")))
                        .child(
                            el().key("badge")
                                .pin(Some(4.0), Some(4.0), None, None)
                                .size(16.0, 16.0)
                                .fill(Color::WHITE),
                        ),
                    _ => row().w_full().h(30.0).child(text(format!("Row {i}"))),
                },
            );
        if matches!(*case, InteriorCase::VirtualStickyHeaders) {
            list = list.virtual_sticky_headers([0, 12, 24, 48]);
        }

        let mut vp = col().key("vp").size(400.0, 260.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        if matches!(*case, InteriorCase::StickyTopChild) {
            vp = vp.child(
                row()
                    .key("banner")
                    .size(400.0, 24.0)
                    .sticky_top(0.0)
                    .child(text("Sticky")),
            );
        }
        col()
            .size(400.0, 300.0)
            .child(row().key("hdr").size(400.0, 40.0).child(text("Top")))
            .child(vp.child(list))
    }

    for (name, case, expect_bounded) in [
        (
            "virtual-sticky-headers",
            InteriorCase::VirtualStickyHeaders,
            false,
        ),
        ("sticky-top-child", InteriorCase::StickyTopChild, true),
        // `vp` already clips both axes and `row()` is `Position::Relative` (`p >= new_scroll_idx`),
        // so contained `.pin(...)` nodes inside unclipped rows now admit bounded remounts cleanly.
        (
            "unclipped-interior-absolute-child",
            InteriorCase::UnclippedInteriorAbsoluteChild,
            true,
        ),
        (
            "clipped-interior-badge",
            InteriorCase::ClippedInteriorAbsoluteBadge,
            true,
        ),
    ] {
        let mut rt_cand = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(case, view, (400.0, 300.0), Env::new(true, 1.0));
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_interior_hazard = 0;

        for step in 0..18 {
            rt_cand.wheel(200.0, 170.0, -110.0);
            rt_ref.wheel(200.0, 170.0, -110.0);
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

        if rt_cand.core().commit.layout.supports_subtree_layout() {
            if expect_bounded {
                assert!(
                    rt_cand.stats.bounded_remounts > 0,
                    "{name}: expected bounded remount"
                );
                assert_eq!(rt_cand.stats.remount_blocked_interior_hazard, 0);
            } else {
                assert_eq!(
                    rt_cand.stats.bounded_remounts, 0,
                    "{name}: must fail closed"
                );
                assert!(
                    rt_cand.stats.remount_blocked_interior_hazard > 0,
                    "{name}: {:?}",
                    rt_cand.stats
                );
            }
        }
    }
}

#[test]
fn font_epoch_bump_and_dpi_resize_transitions_fail_closed_and_recover_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                28.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Entry {i} \u{6F22}")).key("lbl"))
                },
            );
        col()
            .size(420.0, 300.0)
            .child(
                row()
                    .key("hdr")
                    .size(420.0, 40.0)
                    .child(text("Exterior \u{6F22} Title").key("ext-title")),
            )
            .child(
                col()
                    .key("vp")
                    .size(420.0, 260.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    let mut rt_cand = Runtime::new((), view, (420.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (420.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    if rt_cand.core().commit.layout.supports_subtree_layout() {
        let epoch_before = rt_cand.text.text_epoch();
        rt_cand.arm_remount_mid_pass_epoch_bump();
        let ja = crate::text::Language::parse("ja").ok();
        if !rt_ref.core_mut().text.set_language(ja) {
            let _ = rt_ref
                .core_mut()
                .text
                .set_language(crate::text::Language::parse("ko").ok());
        }
        rt_ref.core_mut().commit.text_epoch = rt_ref.text.text_epoch();
        for n in &mut rt_ref.core_mut().tree.nodes {
            if n.text().is_some() {
                n.set_text_epoch(0);
            }
        }

        rt_cand.set_wheel_glide(false);
        rt_ref.set_wheel_glide(false);
        let bounded_before = rt_cand.stats.bounded_remounts;
        let post_before = rt_cand.stats.remount_blocked_post_check;
        rt_cand.wheel(210.0, 180.0, -700.0);
        rt_ref.wheel(210.0, 180.0, -700.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);

        assert_eq!(rt_cand.stats.remount_blocked_post_check, post_before + 1);
        assert_eq!(rt_cand.stats.bounded_remounts, bounded_before);
        assert!(rt_cand.text.text_epoch() > epoch_before);
        let ext_node = rt_cand
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("ext-title"))
            .expect("ext-title");
        assert_eq!(ext_node.text_epoch(), rt_cand.text.text_epoch());
        assert!(rt_cand.stats.layout_solver_visits > rt_cand.stats.layout_total_nodes);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (420.0, 300.0),
            1.0,
            "post mid-pass epoch bump",
        );
    }

    for next_scale in [1.5_f32, 2.0] {
        rt_cand.set_viewport((420.0, 300.0), next_scale);
        rt_ref.set_viewport((420.0, 300.0), next_scale);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (420.0, 300.0),
            next_scale,
            &format!("dpi {next_scale}"),
        );

        let bounded_before = rt_cand.stats.bounded_remounts;
        for step in 0..8 {
            rt_cand.wheel(210.0, 180.0, -120.0);
            rt_ref.wheel(210.0, 180.0, -120.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (420.0, 300.0),
                next_scale,
                &format!("dpi {next_scale} s{step}"),
            );
        }
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(rt_cand.stats.bounded_remounts > bounded_before);
        }
    }
}

#[test]
fn multi_pass_solver_and_placement_telemetry_sums_all_passes_preserving_layout_nodes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(240.0, 160.0)
            .child(
                col()
                    .key("media-box")
                    .size(200.0, 80.0)
                    .child(el().key("pic").aspect_fit(16.0 / 9.0).fill(Color::WHITE)),
            )
            .child(el().key("anchor-btn").size(60.0, 24.0).fill(Color::WHITE))
            .child(
                col()
                    .key("clamped-pop")
                    .size(400.0, 300.0)
                    .fill(Color::WHITE)
                    .anchored_fit("anchor-btn", Side::Bottom, Align::Start, 4.0),
            )
            .child(text("Telemetry check").key("lbl"))
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let total = rt.core().tree.nodes.len();
    assert_eq!(rt.stats.layout_nodes, total);
    assert_eq!(rt.stats.layout_total_nodes, total);
    assert_eq!(rt.stats.layout_commit_kind, Some("rebuild"));
    // The second placement pass only re-places the single clamped `clamped-pop` overlay node.
    assert_eq!(rt.stats.layout_placed_nodes, total + 1);
    assert_eq!(rt.stats.layout_text_visited_nodes, 1);
    assert!(rt.stats.layout_solver_visits > total);
}

#[test]
fn untouched_sibling_virtual_list_and_settled_items_admit_bounded_remount_with_exact_parity() {
    struct SettledItems;
    impl VirtualItems for SettledItems {
        fn version(&self) -> u64 {
            1
        }
        fn keys(&self) -> Vec<String> {
            vec!["acc-0".to_owned(), "acc-1".to_owned(), "acc-2".to_owned()]
        }
        fn build(&self, key: &str) -> El {
            row().w_full().h(20.0).child(text(key.to_owned()))
        }
    }

    struct App {
        items: Rc<SettledItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let sidebar_list = col()
            .key("side-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                80,
                24.0,
                |_: &App, i| Cow::Owned(format!("s-{i}")),
                |_: &App, i| row().w_full().h(24.0).child(text(format!("Side {i}"))),
            );
        let sidebar = col()
            .key("side-vp")
            .w(180.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(sidebar_list);

        let main_list = col()
            .key("main-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                30.0,
                |_: &App, i| Cow::Owned(format!("m-{i}")),
                |_: &App, i| {
                    row()
                        .w_full()
                        .h(if i % 3 == 0 { 42.0 } else { 30.0 })
                        .child(text(format!("Main row {i}")))
                },
            );
        let main_pane = col()
            .key("main-pane")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(row().key("main-hdr").w_full().h(32.0).child(text("Header")))
            .child(
                col()
                    .key("main-vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(main_list),
            );

        let settled = col()
            .key("settled-items")
            .w(120.0)
            .h_full()
            .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>);

        col()
            .size(640.0, 320.0)
            .child(
                row()
                    .key("top-bar")
                    .w_full()
                    .h(28.0)
                    .child(text("Workspace")),
            )
            .child(
                row()
                    .key("body")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .children([sidebar, main_pane, settled]),
            )
    }

    let make = || {
        Runtime::new(
            App {
                items: Rc::new(SettledItems),
            },
            view,
            (640.0, 320.0),
            Env::new(true, 1.0),
        )
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT)
        | rt_ref.frame(DT)
        | rt_cand.wake_deadline().is_some()
        | rt_ref.wake_deadline().is_some()
    {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..16 {
        rt_cand.wheel(320.0, 180.0, -120.0);
        rt_ref.wheel(320.0, 180.0, -120.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (640.0, 320.0),
            1.0,
            &format!("multi-list step {step}"),
        );
    }
    assert!(rt_cand.stats.remounts > remounts0);
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "untouched sibling list + settled virtual_items must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
    }
}

#[test]
fn exterior_layout_reads_ime_cursor_and_paint_live_admit_while_interior_read_and_live_size_block() {
    #[derive(Clone, Copy)]
    enum Case {
        ExteriorReadsAndPaintLive,
        InteriorLayoutRead,
        InteriorLiveHeight,
    }

    struct App {
        case: Case,
        opacity: Live<f32>,
        live_h: Live<f32>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let _ = cx.layout_size("hdr");
        let _ = cx.layout("ext-panel");
        let _ = cx.layout_size("absent-panel");
        if matches!(s.case, Case::InteriorLayoutRead) {
            let _ = cx.layout("rows");
        }
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &App, i| Cow::Owned(format!("r-{i}")),
                |a: &App, i| {
                    let mut r = row()
                        .w_full()
                        .h(28.0)
                        .live_opacity(&a.opacity)
                        .child(text(format!("Row {i}")));
                    if matches!(a.case, Case::InteriorLiveHeight) {
                        r = r.live_height(&a.live_h);
                    }
                    r
                },
            );
        col()
            .size(420.0, 300.0)
            .child(
                row()
                    .key("hdr")
                    .w_full()
                    .h(36.0)
                    .hold_landing_width()
                    .child(text("Header"))
                    .child(el().key("caret").size(2.0, 14.0).ime_cursor())
                    .child(
                        el().key("ext-panel")
                            .size(40.0, 16.0)
                            .live_opacity(&s.opacity),
                    ),
            )
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    for (name, case, expect_bounded) in [
        (
            "exterior-reads-and-paint-live",
            Case::ExteriorReadsAndPaintLive,
            true,
        ),
        ("interior-layout-read", Case::InteriorLayoutRead, false),
        ("interior-live-height", Case::InteriorLiveHeight, false),
    ] {
        let make = || {
            Runtime::new(
                App {
                    case,
                    opacity: Live::new(0.9),
                    live_h: Live::new(28.0),
                },
                view,
                (420.0, 300.0),
                Env::new(true, 1.0),
            )
        };
        let mut rt_cand = make();
        let mut rt_ref = make();
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_cross_boundary = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..16 {
            rt_cand.wheel(200.0, 180.0, -110.0);
            rt_ref.wheel(200.0, 180.0, -110.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (420.0, 300.0),
                1.0,
                &format!("{name} step {step}"),
            );
        }
        assert!(rt_cand.stats.remounts > remounts0, "{name}: must remount");
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            if expect_bounded {
                assert!(
                    rt_cand.stats.bounded_remounts > 0,
                    "{name}: expected bounded remount: {:?}",
                    rt_cand.stats
                );
                assert_eq!(rt_cand.stats.remount_blocked_cross_boundary, 0);
            } else {
                let reasons = rt_cand.stats.remount_cross_boundary_reasons;
                let specific = match case {
                    Case::InteriorLayoutRead => reasons.layout_read,
                    Case::InteriorLiveHeight => reasons.interior_hazard,
                    Case::ExteriorReadsAndPaintLive => unreachable!(),
                };
                assert!(specific > 0, "{name}: {reasons:?}");
                assert_eq!(
                    rt_cand.stats.bounded_remounts, 0,
                    "{name}: must fail closed"
                );
                assert!(
                    rt_cand.stats.remount_blocked_cross_boundary > 0,
                    "{name}: expected CrossBoundary: {:?}",
                    rt_cand.stats
                );
            }
        }
    }
}

#[test]
fn bounded_flex_scrollport_preserves_authored_margins_and_elements_after_remount() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &(), i| Cow::Owned(format!("m-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Margin row {i}")))
                },
            );
        col()
            .size(440.0, 300.0)
            .child(row().key("hdr").w_full().h(36.0).child(text("Header")))
            .child(
                col()
                    .key("vp")
                    .grow(1.0)
                    .min_h(0.0)
                    .ml(12.0)
                    .mr(8.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    let mut rt_cand = Runtime::new((), view, (440.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (440.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    for step in 0..12 {
        rt_cand.wheel(220.0, 180.0, -110.0);
        rt_ref.wheel(220.0, 180.0, -110.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (440.0, 300.0),
            1.0,
            &format!("margin-flex step {step}"),
        );
    }

    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "expected bounded remount"
        );
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert!(
            rt_cand.core().commit.reuse.above_fit_styles.is_empty(),
            "pinned scrollport style must be restored immediately, not left in above_fit_styles"
        );
    }
    let cand_vp = rt_cand
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vp"))
        .expect("cand vp");
    let ref_vp = rt_ref
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vp"))
        .expect("ref vp");
    assert_eq!(
        cand_vp.margin,
        [12.0, 0.0, 8.0, 0.0],
        "Runtime::elements() must report authored margins intact after bounded flex remount"
    );
    assert_eq!(cand_vp.margin, ref_vp.margin);
}

#[test]
fn visible_overflow_auto_min_flex_ancestor_fails_closed_with_exact_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &(), i| Cow::Owned(format!("v-{i}")),
                |_: &(), i| row().w_full().h(28.0).child(text(format!("Row {i}"))),
            );
        // Flex ancestor with default Overflow::Visible and min_size: Auto (no min_h(0.0)):
        // CSS Flexbox §4.5 automatic minimum size depends on child MIN_CONTENT, so it must fail closed.
        let anc = col()
            .key("visible-flex-anc")
            .w_full()
            .grow(1.0)
            .child(row().key("sub-hdr").w_full().h(24.0).child(text("Sub")))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            );
        col()
            .size(400.0, 300.0)
            .child(row().key("hdr").w_full().h(36.0).child(text("Header")))
            .child(anc)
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
            &format!("visible-auto-min-anc step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0);
    assert_eq!(
        rt_cand.stats.bounded_remounts, 0,
        "Overflow::Visible + min_size: Auto flex ancestor must fail closed"
    );
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.remount_blocked_boundary_style > 0,
            "expected BoundaryStyle blocker: {:?}",
            rt_cand.stats
        );
    }
}
