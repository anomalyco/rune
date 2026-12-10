//! Fail-closed fallback, concrete blocker counter, font-epoch/DPI transition, and multi-pass
//! layout telemetry tests for `CommitKind::Remount` `LayoutBoundary`.

use std::borrow::Cow;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::{Align, Color, Cx, El, Env, ScrollSpec, Side, TextStyle};

use super::boundary_parity_tests::{DT, assert_bit_exact_parity};

#[test]
fn ineligible_flex_grow_intrinsic_parent_and_baseline_fail_closed_with_exact_parity() {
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

    for (name, mode) in [
        ("flex-grow", IneligibleStyle::FlexGrowScrollport),
        ("flex-shrink", IneligibleStyle::FlexShrinkScrollport),
        ("percent-width", IneligibleStyle::PercentWidthScrollport),
        (
            "intrinsic-parent",
            IneligibleStyle::IntrinsicAutoHeightParent,
        ),
        (
            "first-in-flow-baseline",
            IneligibleStyle::FirstInFlowWithoutHeader,
        ),
        (
            "items-baseline-ancestor",
            IneligibleStyle::ItemsBaselineAncestor,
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
        assert_eq!(
            rt_cand.stats.bounded_remounts, 0,
            "{name}: must fail closed"
        );
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_full"));
        assert_eq!(
            rt_cand.stats.layout_placed_nodes,
            rt_cand.stats.layout_total_nodes
        );
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand.stats.remount_blocked_boundary_style > 0,
                "{name}: {:?}",
                rt_cand.stats
            );
        }
    }
}

#[test]
fn ineligible_sticky_header_and_escaping_absolute_child_fail_closed_with_exact_parity() {
    #[derive(Clone, Copy)]
    enum InteriorCase {
        VirtualStickyHeaders,
        StickyTopChild,
        EscapingAbsoluteChild,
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
                    InteriorCase::EscapingAbsoluteChild if i % 5 == 0 => row()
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
        ("sticky-top-child", InteriorCase::StickyTopChild, false),
        (
            "escaping-absolute-child",
            InteriorCase::EscapingAbsoluteChild,
            false,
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
        let ja = parley::fontique::Language::parse("ja").ok();
        if !rt_ref.core_mut().text.set_language(ja) {
            let _ = rt_ref
                .core_mut()
                .text
                .set_language(parley::fontique::Language::parse("ko").ok());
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
    assert_eq!(rt.stats.layout_placed_nodes, total * 2);
    assert_eq!(rt.stats.layout_text_visited_nodes, 1);
    #[cfg(not(feature = "baseline-taffy"))]
    assert!(rt.stats.layout_solver_visits > total);
}
