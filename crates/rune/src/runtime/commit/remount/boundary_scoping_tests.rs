//! Bit-exact parity and fail-closed scoping tests for `CommitKind::Remount` `LayoutBoundary`
//! spine-motion and `ScrollportState` admission:
//! - Ancestor pane animating `prop::FRAME` on a `Spring` still admits bounded remounts;
//! - Unrelated sibling `anchored_fit` popover and sibling text selection / frozen text admit;
//! - Focus on the scrollport container itself admits;
//! - Active selection, frozen text, or an overlay anchored *inside* the scrollport still fails
//!   closed with bit-exact parity.

use std::borrow::Cow;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::{Align, Color, Cx, El, Env, ScrollSpec, Side, Spring, TextStyle};

use super::boundary_parity_tests::{DT, assert_bit_exact_parity};

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
        .id
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn byte_x<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> f32 {
    let i = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = rt.core().tree.node(i);
    let left = rt.core().node_target(i)[0] + rt.core().node_inset(n)[0];
    if byte == 0 {
        return left + 0.5;
    }
    let scale = rt.core().env.scale;
    let flow = n.text_layout().expect("laid-out text").view();
    let max_x = flow
        .range_boxes(0, byte, true)
        .into_iter()
        .map(|(bb, _)| bb.x1 / scale)
        .fold(0.0f32, f32::max);
    left + max_x
}

fn drag_select<S: 'static>(
    rt_cand: &mut Runtime<S>,
    rt_ref: &mut Runtime<S>,
    key: &str,
    from_byte: usize,
    to_byte: usize,
) {
    let r = rect_of(rt_cand, key);
    let y = r[1] + r[3] * 0.5;
    let x0 = byte_x(rt_cand, key, from_byte);
    let x1 = byte_x(rt_cand, key, to_byte);
    for rt in [rt_cand, rt_ref] {
        rt.pointer_move(x0, y);
        rt.pointer_down(x0, y);
        rt.pointer_move(x1, y);
        rt.pointer_up(x1, y);
        rt.frame(0.0);
    }
}

#[test]
fn remount_admits_during_ancestor_frame_spring_animation_with_bit_exact_parity() {
    struct SidebarApp {
        wide: bool,
    }

    fn view(s: &SidebarApp, _: &mut Cx<SidebarApp>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                28.0,
                |_: &SidebarApp, i| Cow::Owned(format!("r-{i}")),
                |_: &SidebarApp, i| {
                    row()
                        .w_full()
                        .h(if i % 2 == 0 { 28.0 } else { 40.0 })
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let side = el()
            .key("side-region")
            .w(if s.wide { 220.0 } else { 120.0 })
            .h_full()
            .fill(Color::WHITE);
        let panel = col()
            .key("panel")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(row().key("hdr").w_full().h(32.0).child(text("Main")))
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
        col().size(640.0, 320.0).child(
            row()
                .key("workspace")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .children([side, panel]),
        )
    }

    let make = || {
        let mut rt = Runtime::new(
            SidebarApp { wide: false },
            view,
            (640.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    // Toggle sidebar width on a long spring so ancestor `panel` and `vp` animate `prop::FRAME`.
    rt_cand.update(|s, tx| {
        s.wide = true;
        tx.motion(Spring::new(0.8, 0.0));
    });
    rt_ref.update(|s, tx| {
        s.wide = true;
        tx.motion(Spring::new(0.8, 0.0));
    });
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    let panel_id = node_id(&rt_cand, "panel");
    assert!(
        rt_cand
            .core()
            .scene
            .store()
            .is_animating(panel_id, rune_motion::prop::FRAME),
        "ancestor panel must be animating prop::FRAME before remounts"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let rebuilds0 = rt_cand.stats.rebuilds;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..10 {
        assert!(
            rt_cand
                .core()
                .scene
                .store()
                .is_animating(panel_id, rune_motion::prop::FRAME),
            "step {step}: panel prop::FRAME spring must remain active during remount"
        );
        rt_cand.wheel(440.0, 180.0, -140.0);
        rt_ref.wheel(440.0, 180.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);

        let cand_frame = rt_cand
            .core()
            .scene
            .get(panel_id, rune_motion::prop::FRAME)
            .expect("cand panel frame");
        let ref_frame = rt_ref
            .core()
            .scene
            .get(node_id(&rt_ref, "panel"), rune_motion::prop::FRAME)
            .expect("ref panel frame");
        assert_eq!(
            [
                cand_frame.x.to_bits(),
                cand_frame.y.to_bits(),
                cand_frame.w.to_bits(),
                cand_frame.h.to_bits(),
            ],
            [
                ref_frame.x.to_bits(),
                ref_frame.y.to_bits(),
                ref_frame.w.to_bits(),
                ref_frame.h.to_bits(),
            ],
            "step {step}: animating ancestor scene prop::FRAME must stay bit-exact"
        );
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (640.0, 320.0),
            1.0,
            &format!("ancestor-spring step {step}"),
        );
    }

    assert_eq!(rt_cand.stats.rebuilds, rebuilds0, "must not rebuild");
    assert!(rt_cand.stats.remounts > remounts0, "must take Remount");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "expected bounded remount while ancestor animates prop::FRAME: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.scrollport_state, 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    }

    while rt_cand.frame(DT) | rt_ref.frame(DT) {}
    assert_bit_exact_parity(&rt_cand, &rt_ref, (640.0, 320.0), 1.0, "ancestor-spring settled");
}

#[test]
fn remount_admits_with_unrelated_sibling_anchored_fit_popover_and_selection() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let sibling = col()
            .key("sibling-pane")
            .w(220.0)
            .h_full()
            .gap(12.0)
            .child(
                text("Alpha Beta Gamma")
                    .key("sib-text")
                    .font(TextStyle::new(14.0, 400.0))
                    .selectable(true)
                    .freeze_while_selected(true),
            )
            .child(el().key("sib-btn").size(80.0, 24.0).fill(Color::WHITE))
            .child(
                col()
                    .key("sib-pop")
                    .size(120.0, 400.0)
                    .fill(Color::WHITE)
                    .anchored_fit("sib-btn", Side::Bottom, Align::Start, 4.0)
                    .child(text("Popover").key("sib-pop-lbl")),
            );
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
                        .h(if i % 3 == 0 { 38.0 } else { 28.0 })
                        .child(text(format!("Main {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let main = col()
            .key("main-pane")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(row().key("hdr").w_full().h(32.0).child(text("Main")))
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
        row().size(640.0, 300.0).children([sibling, main])
    }

    let make = || {
        let mut rt = Runtime::new((), view, (640.0, 300.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    assert!(
        !rt_cand.core().commit.reuse.above_fit_styles.is_empty(),
        "sibling anchored_fit popover must be clamped in above_fit_styles"
    );

    drag_select(&mut rt_cand, &mut rt_ref, "sib-text", 0, 5);
    assert_eq!(rt_cand.selected_text().as_deref(), Some("Alpha"));
    assert!(
        !rt_cand.core().edit.selectable.frozen_texts.is_empty(),
        "sibling selection must populate frozen_texts"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..12 {
        rt_cand.wheel(440.0, 180.0, -140.0);
        rt_ref.wheel(440.0, 180.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_eq!(rt_cand.selected_text().as_deref(), Some("Alpha"));
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (640.0, 300.0),
            1.0,
            &format!("sibling-popover-and-selection step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0, "must take Remount");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "unrelated sibling anchored_fit popover + selection must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    }
}

#[test]
fn remount_admits_when_scrollport_container_itself_holds_focus() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                360,
                28.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Focused vp row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        col()
            .size(440.0, 300.0)
            .child(row().key("hdr").w_full().h(36.0).child(text("Header")))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .focusable(true)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
    }

    let make = || {
        let mut rt = Runtime::new((), view, (440.0, 300.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.update(|_, tx| tx.focus("vp", true));
    rt_ref.update(|_, tx| tx.focus("vp", true));
    rt_cand.frame(DT);
    rt_ref.frame(DT);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let vp_path = rt_cand
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("vp"))
        .expect("vp node")
        .path
        .to_string();
    assert_eq!(
        rt_cand.core().kbd.focus.path(),
        Some(vp_path.as_str()),
        "scrollport itself must hold focus"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..12 {
        rt_cand.wheel(220.0, 180.0, -140.0);
        rt_ref.wheel(220.0, 180.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_eq!(
            rt_cand.core().kbd.focus.path(),
            Some(vp_path.as_str()),
            "step {step}: scrollport focus must stay intact"
        );
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (440.0, 300.0),
            1.0,
            &format!("focused-scrollport step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0, "must take Remount");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "focus on scrollport itself must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.scrollport_state, 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    }
}

#[test]
fn remount_falls_back_when_selection_frozen_text_or_anchor_is_inside_scrollport() {
    #[derive(Clone, Copy)]
    enum InnerHazard {
        FrozenSelection,
        PlainSelection,
        AnchoredFitToInterior,
    }

    fn view(case: &InnerHazard, _: &mut Cx<InnerHazard>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                360,
                28.0,
                |_: &InnerHazard, i| Cow::Owned(format!("r-{i}")),
                |_: &InnerHazard, i| {
                    row()
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let mut banner = text("Inner Selectable Banner")
            .key("inner-text")
            .font(TextStyle::new(14.0, 400.0))
            .selectable(true);
        if matches!(*case, InnerHazard::FrozenSelection) {
            banner = banner.freeze_while_selected(true);
        }
        let vp = col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(row().key("inner-hdr").w_full().h(28.0).child(banner))
            .child(list);
        let mut root = col()
            .size(440.0, 300.0)
            .child(row().key("hdr").w_full().h(32.0).child(text("Top")))
            .child(vp);
        if matches!(*case, InnerHazard::AnchoredFitToInterior) {
            root = root.child(
                col()
                    .key("inner-pop")
                    .size(120.0, 400.0)
                    .fill(Color::WHITE)
                    .anchored_fit("inner-hdr", Side::Bottom, Align::Start, 4.0)
                    .child(text("Pinned")),
            );
        }
        root
    }

    for (name, case) in [
        ("frozen-selection-inside", InnerHazard::FrozenSelection),
        ("plain-selection-inside", InnerHazard::PlainSelection),
        ("anchored-fit-to-interior", InnerHazard::AnchoredFitToInterior),
    ] {
        let make = || {
            let mut rt = Runtime::new(case, view, (440.0, 300.0), Env::new(true, 1.0));
            rt.set_wheel_glide(false);
            rt
        };
        let mut rt_cand = make();
        let mut rt_ref = make();
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        match case {
            InnerHazard::FrozenSelection => {
                drag_select(&mut rt_cand, &mut rt_ref, "inner-text", 0, 5);
                assert_eq!(rt_cand.selected_text().as_deref(), Some("Inner"));
                assert!(!rt_cand.core().edit.selectable.frozen_texts.is_empty());
            }
            InnerHazard::PlainSelection => {
                drag_select(&mut rt_cand, &mut rt_ref, "inner-text", 0, 5);
                assert_eq!(rt_cand.selected_text().as_deref(), Some("Inner"));
                assert!(rt_cand.core().edit.selectable.frozen_texts.is_empty());
            }
            InnerHazard::AnchoredFitToInterior => {
                assert!(!rt_cand.core().commit.reuse.above_fit_styles.is_empty());
            }
        }

        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_cross_boundary = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();
        let remounts0 = rt_cand.stats.remounts;

        for step in 0..10 {
            rt_cand.wheel(220.0, 200.0, -140.0);
            rt_ref.wheel(220.0, 200.0, -140.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (440.0, 300.0),
                1.0,
                &format!("{name} step {step}"),
            );
        }

        assert!(rt_cand.stats.remounts > remounts0, "{name}: must take Remount");
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert_eq!(
                rt_cand.stats.bounded_remounts, 0,
                "{name}: interior hazard must fail closed: {:?}",
                rt_cand.stats
            );
            assert!(
                rt_cand.stats.remount_blocked_cross_boundary > 0,
                "{name}: expected CrossBoundary blocker: {:?}",
                rt_cand.stats
            );
            assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_full"));
            if matches!(case, InnerHazard::FrozenSelection | InnerHazard::PlainSelection) {
                assert!(
                    rt_cand.stats.remount_cross_boundary_reasons.scrollport_state > 0,
                    "{name}: expected ScrollportState blocker: {:?}",
                    rt_cand.stats.remount_cross_boundary_reasons
                );
            }
        }
    }
}

#[test]
fn exterior_anchored_fit_popover_preserves_and_reindexes_style_on_resize_after_bounded_remount() {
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
                        .h(if i % 3 == 0 { 44.0 } else { 28.0 })
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let main = col()
            .key("main-pane")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(row().key("hdr").w_full().h(32.0).child(text("Main")))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .h(220.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            );
        let sibling = col()
            .key("sibling-pane")
            .w(220.0)
            .h_full()
            .child(el().key("sib-btn").size(80.0, 24.0).fill(Color::WHITE))
            .child(
                col()
                    .key("sib-pop")
                    .size(120.0, 400.0)
                    .fill(Color::WHITE)
                    .anchored_fit("sib-btn", Side::Bottom, Align::Start, 4.0)
                    .child(text("Popover").key("sib-pop-lbl")),
            );
        row().w_full().h_full().children([main, sibling])
    }

    let make = || {
        let mut rt = Runtime::new((), view, (640.0, 300.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let pop_idx = |rt: &Runtime<()>| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some("sib-pop"))
            .expect("sib-pop node")
    };
    let old_pop_idx = pop_idx(&rt_cand);
    assert!(
        rect_of(&rt_cand, "sib-pop")[3] < 300.0,
        "popover must start clamped in 300pt viewport"
    );
    assert!(
        rt_cand
            .core()
            .commit
            .reuse
            .above_fit_styles
            .iter()
            .any(|&(i, _)| i == old_pop_idx),
        "initial clamp must record old_pop_idx in above_fit_styles"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let dfs_pos = |rt: &Runtime<()>, slot: usize| {
        rt.core().tree.walk_present().position(|s| s == slot).expect("sib-pop present")
    };
    let old_dfs = dfs_pos(&rt_cand, old_pop_idx);
    let mut dfs_shifted = false;

    for step in 0..12 {
        rt_cand.wheel(200.0, 140.0, -140.0);
        rt_ref.wheel(200.0, 140.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (640.0, 300.0),
            1.0,
            &format!("reindex-popover step {step}"),
        );
        let cur_pop_idx = pop_idx(&rt_cand);
        assert_eq!(cur_pop_idx, old_pop_idx, "step {step}: stable SlotId keeps sib-pop at its slot");
        if dfs_pos(&rt_cand, cur_pop_idx) != old_dfs {
            dfs_shifted = true;
        }
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand
                    .core()
                    .commit
                    .reuse
                    .above_fit_styles
                    .iter()
                    .any(|&(i, _)| i == cur_pop_idx),
                "step {step}: above_fit_styles must preserve sib-pop ({cur_pop_idx})"
            );
        }
    }

    assert!(dfs_shifted, "scrolling vp must shift trailing sib-pop DFS position");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(rt_cand.stats.bounded_remounts > 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));

        while rt_cand.frame(DT) {}
        let relayouts0 = rt_cand.stats.relayouts;
        let rebuilds0 = rt_cand.stats.rebuilds;
        rt_cand.set_viewport((640.0, 520.0), 1.0);
        rt_cand.frame(DT);
        while rt_cand.frame(DT) {}

        assert!(
            rt_cand.stats.relayouts > relayouts0,
            "resize must take CommitKind::Relayout"
        );
        assert_eq!(
            rt_cand.stats.rebuilds, rebuilds0,
            "fixed-height vp resize must not fall back to Rebuild"
        );
        let restored_h = rect_of(&rt_cand, "sib-pop")[3];
        assert!(
            (restored_h - 400.0).abs() <= 1e-3,
            "resized popover must restore its original 400pt height, got {restored_h}"
        );
        assert!(
            rt_cand.core().commit.reuse.above_fit_styles.is_empty(),
            "unclamped popover at 520pt height should leave above_fit_styles empty"
        );
    }
}

#[test]
fn unkeyed_scrollport_admits_bounded_remount_with_unrelated_frozen_text_sibling() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                360,
                28.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Unkeyed vp row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let sibling = col().w(220.0).h_full().child(
            text("Frozen Sibling Copy")
                .key("sib-frozen")
                .font(TextStyle::new(14.0, 400.0))
                .selectable(true)
                .freeze_while_selected(true),
        );
        // Intentionally unkeyed scrollport and unkeyed root so scroll_path consists solely of `#N`
        // segments; unrelated frozen sibling text must not match it.
        let unkeyed_vp = col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list);
        row().size(640.0, 300.0).children([sibling, unkeyed_vp])
    }

    let make = || {
        let mut rt = Runtime::new((), view, (640.0, 300.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let scroll_node = rt_cand
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.scroll.is_some())
        .expect("unkeyed scrollport node");
    assert!(scroll_node.key.is_none(), "scrollport must be unkeyed");
    assert!(
        scroll_node
            .path
            .as_str()
            .split('/')
            .all(|seg| seg.starts_with('#')),
        "expected purely unkeyed scroll_path, got {:?}",
        scroll_node.path
    );

    drag_select(&mut rt_cand, &mut rt_ref, "sib-frozen", 0, 6);
    assert_eq!(rt_cand.selected_text().as_deref(), Some("Frozen"));
    assert!(
        !rt_cand.core().edit.selectable.frozen_texts.is_empty(),
        "sibling selection must populate frozen_texts"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..12 {
        rt_cand.wheel(440.0, 180.0, -140.0);
        rt_ref.wheel(440.0, 180.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_eq!(rt_cand.selected_text().as_deref(), Some("Frozen"));
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (640.0, 300.0),
            1.0,
            &format!("unkeyed-scrollport-frozen-sibling step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0, "must take Remount");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "unkeyed scrollport with unrelated frozen sibling must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.scrollport_state, 0);
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
        assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    }
}

#[test]
fn fallback_remount_restores_and_reindexes_clamped_anchored_fit_popover_on_resize() {
    struct NoopItems(std::cell::Cell<u64>);
    impl crate::VirtualItems for NoopItems {
        fn version(&self) -> u64 { self.0.get() }
        fn keys(&self) -> Vec<String> { vec!["vi-0".to_owned()] }
        fn build(&self, key: &str) -> El { row().w_full().h(20.0).child(text(key.to_owned())) }
    }
    struct App { items: std::rc::Rc<NoopItems> }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                28.0,
                |_: &App, i| Cow::Owned(format!("r-{i}")),
                |_: &App, i| {
                    row()
                        .w_full()
                        .h(if i % 3 == 0 { 44.0 } else { 28.0 })
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let main = col().key("main-pane").grow(1.0).min_w(0.0).h_full().child(
            col()
                .key("vp")
                .w_full()
                .h(220.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("noop-items")
                        .w_full()
                        .virtual_items(std::rc::Rc::clone(&s.items) as std::rc::Rc<dyn crate::VirtualItems>),
                )
                .child(list),
        );
        let sibling = col()
            .key("sibling-pane")
            .w(220.0)
            .h_full()
            .child(el().key("sib-btn").size(80.0, 24.0).fill(Color::WHITE))
            .child(
                col()
                    .key("sib-pop")
                    .size(120.0, 400.0)
                    .fill(Color::WHITE)
                    .anchored_fit("sib-btn", Side::Bottom, Align::Start, 4.0)
                    .child(text("Popover").key("sib-pop-lbl")),
            );
        row().w_full().h_full().children([main, sibling])
    }

    let items = std::rc::Rc::new(NoopItems(std::cell::Cell::new(1)));
    let mut rt = Runtime::new(App { items: std::rc::Rc::clone(&items) }, view, (640.0, 300.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    rt.set_remount_layout_boundary(false);
    rt.frame(0.0);
    while rt.frame(DT) {}

    let pop_idx = |rt: &Runtime<App>| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some("sib-pop")).expect("sib-pop")
    };
    let old_pop_idx = pop_idx(&rt);
    assert!(rect_of(&rt, "sib-pop")[3] < 300.0, "popover starts clamped in 300pt viewport");
    assert!(rt.core().commit.reuse.above_fit_styles.iter().any(|&(i, _)| i == old_pop_idx));

    // 1. Scroll through full-remount fallback solve() (`apply_remount_plan` fallback path).
    let (remounts0, rebuilds0) = (rt.stats.remounts, rt.stats.rebuilds);
    let dfs_pos = |rt: &Runtime<App>, slot: usize| {
        rt.core().tree.walk_present().position(|s| s == slot).expect("sib-pop present")
    };
    let old_dfs = dfs_pos(&rt, old_pop_idx);
    let mut dfs_shifted = false;
    for _ in 0..10 {
        rt.wheel(200.0, 120.0, -140.0);
        rt.frame(DT);
        let cur = pop_idx(&rt);
        assert_eq!(cur, old_pop_idx, "stable SlotId keeps sib-pop at its slot during remount");
        dfs_shifted |= dfs_pos(&rt, cur) != old_dfs;
        assert!(
            rt.core().commit.reuse.above_fit_styles.iter().any(|&(i, _)| i == cur),
            "fallback remount solve() must preserve sib-pop ({cur})",
        );
    }
    while rt.frame(DT) {}
    assert!(dfs_shifted && rt.stats.remounts > remounts0 && rt.stats.rebuilds == rebuilds0);
    assert_eq!(rt.stats.layout_commit_kind, Some("remount_full"));

    // 2. Empty-plan remount (`finish_empty_remount` fallback solve()) with clamped popover.
    rt.set_remount_layout_boundary(true);
    let remounts1 = rt.stats.remounts;
    items.0.set(2);
    rt.frame(DT);
    assert!(rt.stats.remounts > remounts1 && rt.stats.rebuilds == rebuilds0);
    let cur_after_empty = pop_idx(&rt);
    assert!(
        rt.core().commit.reuse.above_fit_styles.iter().any(|&(i, _)| i == cur_after_empty),
        "finish_empty_remount fallback solve() must preserve sib-pop authored style",
    );

    // 3. Resize to 520pt: Relayout must expand sib-pop back to its authored 400pt height.
    let relayouts0 = rt.stats.relayouts;
    rt.set_viewport((640.0, 520.0), 1.0);
    rt.frame(DT);
    while rt.frame(DT) {}
    assert!(rt.stats.relayouts > relayouts0 && rt.stats.rebuilds == rebuilds0);
    let restored_h = rect_of(&rt, "sib-pop")[3];
    assert!(
        (restored_h - 400.0).abs() <= 1e-3,
        "clamped popover must expand back to 400pt after fallback remounts, got {restored_h}",
    );
    assert!(rt.core().commit.reuse.above_fit_styles.is_empty());
}
