//! Bit-exact parity and fail-closed tests for admitting empty, reused, out-of-flow exterior
//! `OverlayTarget` leaves during `CommitKind::Remount` `LayoutBoundary` passes.

use std::borrow::Cow;
use std::cell::Cell;

use crate::el::{GrowthSpec, col, el, row, text, text_input};
use crate::runtime::Runtime;
use crate::{
    Color, Cx, Direction, El, Env, EscapeBand, OverlayTarget, ScrollSpec, TextEdit, TextStyle,
};

use super::boundary_parity_tests::{DT, assert_bit_exact_parity};

const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
const TOOLTIPS: OverlayTarget = OverlayTarget::new("tooltips");
const MISSING: OverlayTarget = OverlayTarget::new("missing-layer");

fn settle<S: 'static>(rt_a: &mut Runtime<S>, rt_b: &mut Runtime<S>) {
    while rt_a.frame(DT) | rt_b.frame(DT) {}
}

fn has_live_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn physical_child_count<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    let nodes = &rt.core().tree.nodes;
    let Some(host_idx) = nodes.iter().position(|n| n.key.as_deref() == Some(key)) else {
        return 0;
    };
    nodes
        .iter()
        .filter(|n| n.parent() == Some(host_idx))
        .count()
}

fn assert_empty_overlay_host_matches<S: 'static>(
    rt_cand: &Runtime<S>,
    rt_ref: &Runtime<S>,
    key: &str,
    label: &str,
) {
    let cand_nodes = &rt_cand.core().tree.nodes;
    let ref_nodes = &rt_ref.core().tree.nodes;
    let cand_idx = cand_nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{label}: missing overlay host {key:?} in candidate"));
    let ref_idx = ref_nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{label}: missing overlay host {key:?} in reference"));
    let ca = &cand_nodes[cand_idx];
    let cb = &ref_nodes[ref_idx];
    assert_eq!(cand_idx, ref_idx, "{label}: host index mismatch");
    assert_eq!(ca.id, cb.id, "{label}: host id mismatch");
    assert_eq!(ca.path, cb.path, "{label}: host path mismatch");
    assert!(ca.has_portal_state(), "{label}: host keeps overlay_target");
    assert!(!ca.owns_portal(), "{label}: host owns no portal");
    assert!(
        ca.portal_meta().is_none(),
        "{label}: host has no portal meta"
    );
    assert_eq!(
        physical_child_count(rt_cand, key),
        0,
        "{label}: host must remain empty"
    );
    assert!(
        !rt_cand.core().tree.has_portal,
        "{label}: no active portal roots"
    );
}

#[test]
fn empty_pinned_exterior_overlay_target_admits_with_bit_exact_parity_and_hit_focus_baseline() {
    struct OverlayWorkspace {
        rtl: bool,
        dual_targets: bool,
        composer: TextEdit,
        views: Cell<u32>,
    }

    fn view(s: &OverlayWorkspace, _: &mut Cx<OverlayWorkspace>) -> El {
        s.views.set(s.views.get() + 1);
        let header = row()
            .key("header")
            .size(900.0, 44.0)
            .padding(8.0)
            .gap(12.0)
            .child(
                text("Overlay Workspace")
                    .key("hdr-title")
                    .font(TextStyle::new(15.0, 600.0))
                    .color(Color::WHITE),
            )
            .child(
                el().key("hdr-btn")
                    .size(72.0, 22.0)
                    .role("button")
                    .label("Action")
                    .focusable(true)
                    .fill(Color::WHITE),
            );

        let mut sidebar = col()
            .key("sidebar")
            .size(200.0, 508.0)
            .padding(6.0)
            .gap(2.0);
        for i in 0..160 {
            sidebar = sidebar.child(
                row().key(format!("nav-{i}")).size(188.0, 18.0).child(
                    text(format!("Nav {i}"))
                        .key(format!("nav-lbl-{i}"))
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE),
                ),
            );
        }

        let mut inspector = col()
            .key("inspector")
            .size(180.0, 508.0)
            .padding(6.0)
            .gap(2.0);
        for i in 0..120 {
            inspector = inspector.child(
                row().key(format!("ins-{i}")).size(168.0, 16.0).child(
                    text(format!("Stat {i}"))
                        .key(format!("ins-lbl-{i}"))
                        .font(TextStyle::new(11.0, 400.0))
                        .color(Color::WHITE),
                ),
            );
        }

        let footer = row()
            .key("footer")
            .size(900.0, 48.0)
            .padding(8.0)
            .gap(10.0)
            .child(
                text_input(&s.composer, TextStyle::new(13.0, 400.0))
                    .key("composer")
                    .single_line()
                    .size(640.0, 32.0)
                    .on_edit(|a: &mut OverlayWorkspace| &mut a.composer),
            )
            .child(
                text("Ready")
                    .key("status-lbl")
                    .font(TextStyle::new(12.0, 500.0))
                    .color(Color::WHITE),
            );

        let list = col()
            .key("timeline-rows")
            .w_full()
            .gap(4.0)
            .growth(GrowthSpec::default())
            .virtual_rows(
                500,
                32.0,
                |_: &OverlayWorkspace, i| Cow::Owned(format!("msg-{i}")),
                |_: &OverlayWorkspace, i| {
                    let h = if i % 3 == 0 { 44.0 } else { 28.0 };
                    row().w_full().h(h).padding(4.0).child(
                        text(format!("Message {i} with baseline text"))
                            .key("body")
                            .font(TextStyle::new(13.0, 400.0))
                            .color(Color::WHITE),
                    )
                },
            );

        let mut scrollport = col()
            .key("timeline-vp")
            .size(520.0, 508.0)
            .padding(6.0)
            .border(1.0, Color::WHITE)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list);
        if s.rtl {
            scrollport = scrollport.dir(Direction::Rtl);
        }

        let mut root = col()
            .key("root")
            .size(900.0, 600.0)
            .child(header)
            .child(
                row()
                    .key("body-band")
                    .size(900.0, 508.0)
                    .children([sidebar, scrollport, inspector]),
            )
            .child(footer)
            .child(
                el().key("overlay-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .escape_band(EscapeBand::POPOVER)
                    .overlay_target(POPOVERS),
            );
        if s.dual_targets {
            root = root.child(
                el().key("tooltip-host")
                    .absolute(16.0, 16.0)
                    .size(240.0, 120.0)
                    .escape_band(EscapeBand::TOOLTIP)
                    .overlay_target(TOOLTIPS),
            );
        }
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        root
    }

    let vp = (900.0, 600.0);
    for (name, rtl, dual_targets, scale) in [
        ("single-ltr-1x", false, false, 1.0_f32),
        ("single-ltr-1.5x", false, false, 1.5),
        ("single-rtl-1.5x", true, false, 1.5),
        ("dual-targets-2x", false, true, 2.0),
    ] {
        let make = || {
            Runtime::new(
                OverlayWorkspace {
                    rtl,
                    dual_targets,
                    composer: TextEdit::new("exterior draft"),
                    views: Cell::new(0),
                },
                view,
                vp,
                Env::new(true, scale),
            )
        };
        let mut rt_bounded = make();
        let mut rt_ref = make();
        rt_ref.set_remount_layout_boundary(false);

        rt_bounded.frame(0.0);
        rt_ref.frame(0.0);
        settle(&mut rt_bounded, &mut rt_ref);

        let total_nodes = rt_bounded.core().tree.nodes.len();
        assert!(
            total_nodes > 600,
            "{name}: expected >600 nodes, got {total_nodes}"
        );
        let (views0, bounded0, remounts0) = (
            rt_bounded.state.views.get(),
            rt_bounded.stats.bounded_remounts,
            rt_bounded.stats.remounts,
        );
        let mut max_b_visits = 0usize;

        for step in 0..24 {
            let dy = if step < 16 { -140.0 } else { 140.0 };
            let c_before = rt_bounded.stats.commits;
            rt_bounded.wheel(450.0, 300.0, dy);
            rt_ref.wheel(450.0, 300.0, dy);
            rt_bounded.frame(DT);
            rt_ref.frame(DT);

            if rt_bounded.stats.commits > c_before {
                max_b_visits = max_b_visits.max(rt_bounded.stats.layout_solver_visits);
            }
            let tag = format!("{name} step={step}");
            assert_bit_exact_parity(&rt_bounded, &rt_ref, vp, scale, &tag);
            assert_empty_overlay_host_matches(&rt_bounded, &rt_ref, "overlay-host", &tag);
            if dual_targets {
                assert_empty_overlay_host_matches(&rt_bounded, &rt_ref, "tooltip-host", &tag);
            }
        }

        assert_eq!(
            rt_bounded.state.views.get(),
            views0,
            "{name}: remount must not re-run view"
        );
        assert!(
            rt_bounded.stats.remounts > remounts0,
            "{name}: expected remounts"
        );

        if rt_bounded.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_bounded.stats.bounded_remounts > bounded0,
                "{name}: empty exterior overlay_target must admit bounded remount: {:?}",
                rt_bounded.stats
            );
            assert_eq!(
                rt_bounded.stats.remount_boundary_blocked_total(),
                0,
                "{name}: unexpected boundary blocker: {:?}",
                rt_bounded.stats
            );
            assert_eq!(
                rt_bounded.stats.layout_commit_kind,
                Some("remount_bounded"),
                "{name}: expected remount_bounded"
            );
            assert!(
                max_b_visits > 0 && max_b_visits * 4 < total_nodes,
                "{name}: expected subtree solver visits << total ({max_b_visits} vs {total_nodes})"
            );
        }

        rt_bounded.click("composer");
        rt_ref.click("composer");
        assert!(
            rt_bounded
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("composer") && e.focused),
            "{name}: composer focus lost"
        );
        assert_bit_exact_parity(&rt_bounded, &rt_ref, vp, scale, &format!("{name} focus"));
    }
}

#[test]
fn portaled_row_open_scroll_and_close_fails_closed_then_recovers_bounded_remount() {
    struct RowPortalApp {
        open_portal_row: Option<usize>,
    }

    fn view(_: &RowPortalApp, _: &mut Cx<RowPortalApp>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                30.0,
                |_: &RowPortalApp, i| Cow::Owned(format!("r-{i}")),
                |s: &RowPortalApp, i| {
                    let row_el = row()
                        .w_full()
                        .h(30.0)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)));
                    if s.open_portal_row == Some(i) {
                        row_el.portal(
                            POPOVERS,
                            col()
                                .key("row-pop")
                                .role("dialog")
                                .label("Row Popover")
                                .size(80.0, 24.0)
                                .fill(Color::WHITE)
                                .child(text("Pop")),
                        )
                    } else {
                        row_el
                    }
                },
            );

        col()
            .key("root")
            .size(420.0, 300.0)
            .child(
                row()
                    .key("hdr")
                    .size(420.0, 40.0)
                    .child(text("Header").font(TextStyle::new(14.0, 600.0))),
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
            .child(
                el().key("overlay-host")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .escape_band(EscapeBand::POPOVER)
                    .overlay_target(POPOVERS),
            )
    }

    let vp = (420.0, 300.0);
    let mut rt_cand = Runtime::new(
        RowPortalApp {
            open_portal_row: None,
        },
        view,
        vp,
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        RowPortalApp {
            open_portal_row: None,
        },
        view,
        vp,
        Env::new(true, 1.0),
    );
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.set_wheel_glide(false);
    rt_ref.set_wheel_glide(false);

    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    settle(&mut rt_cand, &mut rt_ref);

    // Phase A: empty overlay host admits bounded remounts.
    rt_cand.stats.bounded_remounts = 0;
    for step in 0..8 {
        rt_cand.wheel(210.0, 180.0, -60.0);
        rt_ref.wheel(210.0, 180.0, -60.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, &format!("closed step {step}"));
    }
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(rt_cand.stats.bounded_remounts > 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
    }

    // Phase B: open a portal on a row near the trailing edge of the mounted window so small
    // downward scroll shifts keep it mounted while taking `CommitKind::Remount` -> fail closed.
    let mounted_range = rt_cand
        .core()
        .commit
        .virtuals
        .values()
        .next()
        .expect("virtual list")
        .range
        .clone();
    let open_row = mounted_range.end.saturating_sub(2);
    rt_cand.update(|s, _| s.open_portal_row = Some(open_row));
    rt_ref.update(|s, _| s.open_portal_row = Some(open_row));
    settle(&mut rt_cand, &mut rt_ref);

    assert!(has_live_key(&rt_cand, "row-pop"), "portal must be live");
    assert_eq!(
        physical_child_count(&rt_cand, "overlay-host"),
        1,
        "portal must relocate under overlay-host"
    );
    assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, "portal opened");

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_cross_boundary = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let remounts_before = rt_cand.stats.remounts;
    for step in 0..16 {
        rt_cand.wheel(210.0, 180.0, -35.0);
        rt_ref.wheel(210.0, 180.0, -35.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            vp,
            1.0,
            &format!("open-staying step {step}"),
        );
        if rt_cand.stats.remounts > remounts_before {
            assert!(
                has_live_key(&rt_cand, "row-pop"),
                "open_row must stay mounted on first small remount"
            );
            break;
        }
    }
    assert!(
        rt_cand.stats.remounts > remounts_before,
        "expected Remount while portaled row stays mounted"
    );
    assert_eq!(
        rt_cand.stats.bounded_remounts, 0,
        "active portaled row must fail closed"
    );
    assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_full"));
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.remount_blocked_cross_boundary > 0,
            "expected CrossBoundary blocker while portal is open: {:?}",
            rt_cand.stats
        );
    }

    // Phase C: scroll the portaled row out of the window (leaving-portal fallback), then back in
    // (newly-emitted-portal fallback), checking bit-exact parity at every step.
    for step in 0..30 {
        let was_live = has_live_key(&rt_cand, "row-pop");
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(210.0, 180.0, -160.0);
        rt_ref.wheel(210.0, 180.0, -160.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, &format!("leave step {step}"));
        if was_live {
            assert_eq!(
                rt_cand.stats.bounded_remounts, bounded_before,
                "step leaving an active portal must not take bounded remount"
            );
        }
        if !has_live_key(&rt_cand, "row-pop") {
            break;
        }
    }
    assert!(
        !has_live_key(&rt_cand, "row-pop"),
        "portal must unmount once owner row leaves window"
    );

    for step in 0..30 {
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(210.0, 180.0, 160.0);
        rt_ref.wheel(210.0, 180.0, 160.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, &format!("reenter step {step}"));
        if has_live_key(&rt_cand, "row-pop") {
            assert_eq!(
                rt_cand.stats.bounded_remounts, bounded_before,
                "step re-entering a portaled row must fall back to full rebuild"
            );
            break;
        }
    }
    assert!(
        has_live_key(&rt_cand, "row-pop"),
        "portal must remount when owner row re-enters window"
    );

    // Phase D: close the portal and verify bounded remounts recover cleanly.
    rt_cand.update(|s, _| s.open_portal_row = None);
    rt_ref.update(|s, _| s.open_portal_row = None);
    settle(&mut rt_cand, &mut rt_ref);
    assert!(!has_live_key(&rt_cand, "row-pop"));
    assert_eq!(physical_child_count(&rt_cand, "overlay-host"), 0);
    assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, "portal closed");

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_cross_boundary = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    for step in 0..10 {
        rt_cand.wheel(210.0, 180.0, -90.0);
        rt_ref.wheel(210.0, 180.0, -90.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            vp,
            1.0,
            &format!("recovered step {step}"),
        );
    }
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(rt_cand.stats.bounded_remounts > 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    }
}

#[test]
fn ineligible_overlay_targets_and_active_portals_fail_closed_with_exact_parity() {
    #[derive(Clone, Copy)]
    enum RejectCase {
        InFlowExteriorTarget,
        AutoPlacedOofExteriorTarget,
        NonEmptyExteriorTarget,
        SpineOverlayTarget,
        InteriorOverlayTarget,
        DuplicateExteriorTarget,
        ExteriorActivePortal,
        MissingTargetFallbackPortal,
    }

    fn view(case: &RejectCase, _: &mut Cx<RejectCase>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                30.0,
                |_: &RejectCase, i| Cow::Owned(format!("r-{i}")),
                |_: &RejectCase, i| {
                    row()
                        .w_full()
                        .h(30.0)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );

        let mut hdr = row().key("hdr").size(400.0, 40.0).child(text("Header"));
        let vp_h = if matches!(*case, RejectCase::InFlowExteriorTarget) {
            240.0
        } else {
            260.0
        };
        let mut vp = col()
            .key("vp")
            .size(400.0, vp_h)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list);

        match *case {
            RejectCase::InFlowExteriorTarget => col()
                .size(400.0, 300.0)
                .child(hdr)
                .child(vp)
                .child(el().key("host").size(400.0, 20.0).overlay_target(POPOVERS)),
            RejectCase::AutoPlacedOofExteriorTarget => col()
                .size(400.0, 300.0)
                .child(hdr)
                .child(vp)
                .child(el().key("host").absolute(0.0, 0.0).overlay_target(POPOVERS)),
            RejectCase::NonEmptyExteriorTarget => {
                col().size(400.0, 300.0).child(hdr).child(vp).child(
                    el().key("host")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS)
                        .child(el().key("static-kid").size(10.0, 10.0).fill(Color::WHITE)),
                )
            }
            RejectCase::SpineOverlayTarget => col()
                .size(400.0, 300.0)
                .overlay_target(POPOVERS)
                .child(hdr)
                .child(vp),
            RejectCase::InteriorOverlayTarget => {
                vp = vp.child(
                    el().key("inner-host")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS),
                );
                col().size(400.0, 300.0).child(hdr).child(vp)
            }
            RejectCase::DuplicateExteriorTarget => col()
                .size(400.0, 300.0)
                .child(hdr)
                .child(vp)
                .child(
                    el().key("host-a")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS),
                )
                .child(
                    el().key("host-b")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS),
                ),
            RejectCase::ExteriorActivePortal => {
                hdr = hdr.portal(
                    POPOVERS,
                    col().key("hdr-pop").size(80.0, 24.0).fill(Color::WHITE),
                );
                col().size(400.0, 300.0).child(hdr).child(vp).child(
                    el().key("host")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS),
                )
            }
            RejectCase::MissingTargetFallbackPortal => {
                hdr = hdr.portal(
                    MISSING,
                    col().key("fb-pop").size(80.0, 24.0).fill(Color::WHITE),
                );
                col().size(400.0, 300.0).child(hdr).child(vp).child(
                    el().key("host")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .overlay_target(POPOVERS),
                )
            }
        }
    }

    for (name, case, expect_interior_hazard) in [
        (
            "in-flow-exterior-target",
            RejectCase::InFlowExteriorTarget,
            false,
        ),
        (
            "auto-placed-oof-exterior-target",
            RejectCase::AutoPlacedOofExteriorTarget,
            false,
        ),
        (
            "non-empty-exterior-target",
            RejectCase::NonEmptyExteriorTarget,
            false,
        ),
        (
            "spine-overlay-target",
            RejectCase::SpineOverlayTarget,
            false,
        ),
        (
            "interior-overlay-target",
            RejectCase::InteriorOverlayTarget,
            true,
        ),
        (
            "duplicate-exterior-target",
            RejectCase::DuplicateExteriorTarget,
            false,
        ),
        (
            "exterior-active-portal",
            RejectCase::ExteriorActivePortal,
            false,
        ),
        (
            "missing-target-fallback-portal",
            RejectCase::MissingTargetFallbackPortal,
            false,
        ),
    ] {
        let vp = (400.0, 300.0);
        let mut rt_cand = Runtime::new(case, view, vp, Env::new(true, 1.0));
        let mut rt_ref = Runtime::new(case, view, vp, Env::new(true, 1.0));
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        settle(&mut rt_cand, &mut rt_ref);

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_cross_boundary = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();
        rt_cand.stats.remount_blocked_interior_hazard = 0;
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..16 {
            rt_cand.wheel(200.0, 170.0, -110.0);
            rt_ref.wheel(200.0, 170.0, -110.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(&rt_cand, &rt_ref, vp, 1.0, &format!("{name} step {step}"));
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
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            if expect_interior_hazard {
                assert!(
                    rt_cand.stats.remount_blocked_interior_hazard > 0,
                    "{name}: expected InteriorHazard: {:?}",
                    rt_cand.stats
                );
            } else {
                assert!(
                    rt_cand.stats.remount_blocked_cross_boundary > 0,
                    "{name}: expected CrossBoundary: {:?}",
                    rt_cand.stats
                );
            }
        }
    }
}
