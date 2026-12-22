//! Compaction-survival and subroot-fallback regression tests for `El::live_text_reflow`.

use rune_layout::prelude::{
    AlignItems, AlignItemsKeyword, Contain, Dimension, Display, JustifyItems, LengthPercentage,
    LengthPercentageAuto, Overflow, Position, Rect,
};

use crate::el::{Align, Side, col, el, row, text, text_input};
use crate::{Cx, El, Env, LiveText, Runtime, ScrollSpec, Spring, TextEdit, TextStyle, Tx};

use super::LiveTextReflow;
use super::live_text_reflow_tests::{
    BADGE, DT, INK, PILL_BG, assert_rect_eq, find_node, probe_reflow_subroot, rect_of, settle,
};
use super::reflow::{
    SUBTREE_BUMP_AFTER_COMPUTE, SUBTREE_BUMP_BEFORE_RELAYOUT, arm_subtree_epoch_bump,
};

#[test]
fn exiting_live_text_and_reflow_nodes_survive_layout_store_compaction() {
    struct S {
        show: bool,
        plain: LiveText,
        reflow: LiveText,
        wrapped: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle")
                        .key("plain")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text(&s.plain)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("reflow")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.reflow)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("wrapped")
                        .w(100.0)
                        .wrap()
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.wrapped)
                        .transition(fade),
                );
        }
        root
    }

    let plain = LiveText::new("Idle");
    let reflow = LiveText::new("Idle");
    let wrapped = LiveText::new("Idle");
    let mut rt = Runtime::new(
        S { show: true, plain: plain.clone(), reflow: reflow.clone(), wrapped: wrapped.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(true);
    rt.frame(0.0);
    rt.frame(DT);

    // Drop 400+ nodes in one animated commit so LayoutStore compacts while the 3 labels exit.
    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    assert_eq!(rt.core().tree.present_count(), 1, "only root remains mounted after removing all children");
    for key in ["plain", "reflow", "wrapped"] {
        let idx = rt
            .core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected exiting node {key:?}"));
        assert!(rt.core().tree.is_exiting(idx), "{key} must sit in the retired exiting tail");
        let n = rt.core().tree.node(idx);
        assert!(rt.core().is_exiting(n.id));
        assert!(rt.core().commit.layout.mounted_style(n.id.0, n.taffy).is_none());
        if rt.core().commit.layout.supports_subtree_layout() {
            assert!(rt.core().commit.layout.storage_stats().slot_capacity > idx, "exiting {key} stays pinned until pruned");
        }
    }

    // Mutate all three exiting LiveText sources (including live_only check) without panicking.
    assert!(plain.set("Busy"));
    assert!(reflow.set("Busy longer"));
    assert!(wrapped.set_instant("Wrapped update during exit"));
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        assert!(s.reflow.set_instant("Still fading"));
        tx.live_only();
    });
    rt.frame(DT);

    for (key, expected) in [
        ("plain", "Busy"),
        ("reflow", "Still fading"),
        ("wrapped", "Wrapped update during exit"),
    ] {
        let n = find_node(&rt, key);
        assert_eq!(n.text().unwrap().content, expected);
        assert!(n.text_layout().is_some(), "exiting {key} must retain a laid-out text buffer");
    }

    settle(&mut rt, 240);
    for key in ["plain", "reflow", "wrapped"] {
        assert!(
            rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key)).is_none(),
            "exiting {key} must prune once its fade finishes"
        );
    }
    rt.rest();
    if rt.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt.core().commit.layout.storage_stats().slot_capacity < 400,
            "LayoutStore must compact after exiting nodes finish and prune"
        );
    }
}

#[test]
fn exiting_inline_box_live_text_survives_layout_store_compaction() {
    struct S {
        show: bool,
        status: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle ")
                        .key("inline_lbl")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .inline(4, crate::InlineBox::new(14.0, 14.0), el().key("chip").fill(BADGE))
                        .live_text(&s.status)
                        .transition(fade),
                );
        }
        root
    }

    let status = LiveText::new("Idle ");
    let mut rt = Runtime::new(
        S { show: true, status: status.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    assert!(status.set("Done now"));
    rt.frame(DT);
    assert_eq!(find_node(&rt, "inline_lbl").text().unwrap().content, "Done now");

    settle(&mut rt, 240);
    assert!(!rt.core().tree.find_slot(|n| n.key.as_deref() == Some("inline_lbl")).is_some());
}

#[test]
fn external_above_boundary_and_span_y_targeting_subroot_fall_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        match mode {
            // 0: external El::above anchored to badge inside fixed-size slot.
            0 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(500.0, 200.0)
                    .pt(40.0)
                    .pl(20.0)
                    .child(
                        row()
                            .key("slot")
                            .size(360.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("badge").size(24.0, 20.0).fill(BADGE)),
                    )
                    .child(el().key("dep").size(50.0, 16.0).fill(PILL_BG).above("badge", 4.0))
            }
            // 1: external El::anchored with El::anchored_in boundary inside fixed-size slot.
            // 2: external El::anchored_backdrop with El::anchored_in boundary inside fixed-size slot.
            1 | 2 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                let dep = if mode == 1 {
                    el().key("dep")
                        .size(60.0, 16.0)
                        .fill(PILL_BG)
                        .anchored("ext_trig", Side::Bottom, Align::Start, 4.0)
                        .anchored_in("bound_box")
                        .anchored_margin(0.0)
                } else {
                    el().key("dep").size(40.0, 20.0).fill(PILL_BG).anchored_backdrop("ext_trig").anchored_in("bound_box")
                };
                col()
                    .size(500.0, 200.0)
                    .pt(20.0)
                    .pl(20.0)
                    .child(row().pl(10.0).child(el().key("ext_trig").size(20.0, 20.0).fill(BADGE)))
                    .child(
                        row()
                            .key("slot")
                            .size(420.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("bound_box").size(140.0, 30.0).fill(BADGE)),
                    )
                    .child(dep)
            }
            // 3: external El::span_y_of sibling of fixed-size slot targeting descendant inside slot.
            _ => {
                let mut lbl = text(label)
                    .key("lbl")
                    .w_full()
                    .wrap()
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(300.0, 240.0)
                    .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                    .child(
                        col()
                            .key("slot")
                            .size(140.0, 200.0)
                            .gap(4.0)
                            .child(lbl)
                            .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
                    )
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Much longer live status shifting badge"),
        (1u8, "Much longer live status shifting boundary"),
        (2u8, "Much longer live status shifting backdrop"),
        (3u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (500.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        if mode == 2 {
            assert!(rt.core().tree.input_indices.has_backdrop_boundary);
        }
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with fresh indices");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let moved = (dep1[0] - dep0[0]).abs() + (dep1[1] - dep0[1]).abs();
        assert!(moved > 10.0, "mode {mode} external dependent must move: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (500.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("mode {mode} dep"));
        assert_rect_eq(rect_of(&rt, "lbl"), rect_of(&ref_rt, "lbl"), &format!("mode {mode} lbl"));

        // Stale InputIndices fallback must also detect the external dependency.
        rt.core_mut().nodes_replaced();
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with stale indices");
    }
}

#[test]
fn above_span_y_or_aspect_fit_inside_subroot_falls_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if mode == 1 {
            lbl = lbl.w_full().wrap();
        }
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let slot = match mode {
            // 0: El::above inside fixed-size slot.
            0 => row()
                .key("slot")
                .size(360.0, 60.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(el().key("badge").size(24.0, 20.0).fill(BADGE))
                .child(el().key("dep").size(40.0, 14.0).fill(PILL_BG).above("badge", 4.0)),
            // 1: El::span_y_of inside fixed-size slot.
            1 => col()
                .key("slot")
                .size(140.0, 200.0)
                .gap(4.0)
                .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                .child(lbl)
                .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
            // 2: El::aspect_fit inside fixed-size slot shrinks when growing pill takes room.
            _ => row()
                .key("slot")
                .size(300.0, 120.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(col().grow(1.0).min_w(0.0).h_full().child(el().key("dep").aspect_fit(2.0).fill(BADGE))),
        };
        col().size(420.0, 240.0).pt(30.0).pl(20.0).child(slot)
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Long live status moving interior badge"),
        (1u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
        (2u8, "Wide live status squeezing box"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (420.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "interior mode {mode} must fall back");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let delta = (0..4).map(|i| (dep1[i] - dep0[i]).abs()).sum::<f32>();
        assert!(delta > 5.0, "interior mode {mode} dep must update: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (420.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("interior mode {mode} dep"));
    }
}

fn node_index_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

#[test]
fn percentage_box_model_subroot_rules_match_full_layout() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if matches!(mode, 2 | 3 | 10) {
            lbl = lbl.w_full().wrap();
        }
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        match mode {
            // 0: percentage padding on fixed-size subroot resolves against parent width (500), not 200.
            0 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
                slot.style.modify_cold(|s| {
                    let p = LengthPercentage::percent(0.1);
                    s.padding = Rect { left: p, right: p, top: p, bottom: p };
                });
                col().size(500.0, 200.0).child(slot)
            }
            // 1: percentage margin on fixed-size subroot.
            1 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
                slot.style.modify_cold(|s| {
                    s.margin.left = LengthPercentageAuto::percent(0.1);
                });
                col().size(500.0, 200.0).child(slot)
            }
            // 2: percentage height inside a definite parent; 3: inside an auto-height parent.
            2 | 3 => {
                let slot = col().key("slot").w(200.0).h_frac(0.5).child(lbl).child(el().key("badge").size(16.0, 16.0));
                if mode == 2 {
                    col().size(500.0, 200.0).child(slot)
                } else {
                    col().size(500.0, 200.0).child(col().w(300.0).child(slot))
                }
            }
            // 4: percentage max-width (0.8 * 300 = 240 vs wrong 0.8 * 200 = 160).
            4 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0));
                slot.style.set_max_width(LengthPercentageAuto::percent(0.8));
                col().size(300.0, 200.0).child(slot)
            }
            // 5: percentage gap on fixed-size subroot.
            5 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0));
                slot.style.modify_cold(|s| s.gap.width = LengthPercentage::percent(0.1));
                col().size(400.0, 200.0).child(slot)
            }
            // 6: percentage flex-basis on fixed-size subroot.
            6 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0));
                slot.style.set_flex_basis(Dimension::percent(0.5));
                row().size(400.0, 200.0).child(slot)
            }
            // 7: percentage inset on fixed-size subroot.
            7 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 120.0)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0));
                slot.style.modify_cold(|s| s.inset.left = LengthPercentageAuto::percent(0.1));
                col().size(400.0, 200.0).child(slot)
            }
            // 8: definite-size overflow:hidden container with percentage-height child stays independent.
            // 9: definite-size scroll container with percentage-height child stays independent.
            8 | 9 => {
                let inner = row()
                    .key("inner")
                    .h_frac(0.5)
                    .child(row().key("pill").px(6.0).child(lbl))
                    .child(el().key("badge").size(16.0, 16.0));
                let mut slot = col().key("slot").size(240.0, 120.0).padding(8.0).child(inner);
                if mode == 8 {
                    slot.style.set_overflow(Overflow::Hidden, Overflow::Hidden);
                } else {
                    slot = slot.scroll(ScrollSpec { stick_bottom: false });
                }
                col().size(400.0, 200.0).child(slot)
            }
            // 10: auto-height subroot with percentage-height child falls back to full layout.
            10 => {
                let slot = col()
                    .key("slot")
                    .w(200.0)
                    .child(lbl)
                    .child(el().key("badge").w(20.0).h_frac(0.5));
                col().size(400.0, 200.0).child(slot)
            }
            // 11: flex-shrink with auto min-width on visible axis rejects shrinking-bound subroot.
            _ => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 40.0)
                    .child(lbl);
                slot.style.modify_cold(|s| {
                    s.flex_shrink = 1.0;
                    s.min_size.width = LengthPercentageAuto::AUTO;
                });
                row()
                    .size(200.0, 80.0)
                    .child(slot)
                    .child(el().key("badge").size(200.0, 40.0).shrink().fill(BADGE))
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let init = if s.mode == 11 { "Superlongunbreakablewordwithoutspaces" } else { "Hi" };
        build(s.mode, init, Some(&s.status))
    }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let supports_subtree = Runtime::new(
        (),
        |_: &(), _| el().size(10.0, 10.0),
        (10.0, 10.0),
        Env::new(true, 1.0),
    )
    .core()
    .commit
    .layout
    .supports_subtree_layout();

    for mode in 0u8..=11 {
        let (init, next) = if mode == 11 {
            ("Superlongunbreakablewordwithoutspaces", "Hi")
        } else {
            ("Hi", "First line wrapping onto a second line inside the box")
        };
        let status = LiveText::new(init);
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (500.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let slot_idx = node_index_of(&rt, "slot");
        let subroot = probe_reflow_subroot(&rt, "lbl");
        if supports_subtree && matches!(mode, 8 | 9) {
            assert_eq!(subroot, Some(slot_idx), "mode {mode} definite container must remain independent");
        } else {
            assert_eq!(subroot, None, "mode {mode} must fall back to full layout");
        }

        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0, "mode {mode} must stay at 0 commits");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (500.0, 200.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        for key in ["slot", "lbl", "badge"] {
            assert_rect_eq(rect_of(&rt, key), rect_of(&ref_rt, key), &format!("pct mode {mode} {key}"));
        }
    }
}

#[test]
fn multilevel_flex_and_grid_baseline_alignment_matches_full_layout() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label)
            .key("lbl")
            .w_full()
            .wrap()
            .font(TextStyle::new(13.0, 400.0).lh(18.0))
            .color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let mut slot = col().key("slot").size(120.0, 100.0).justify_center().child(lbl);
        if mode == 4 {
            slot.style.set_contain(Contain::LAYOUT);
        }
        let mut wrap = col().key("wrap").child(slot);
        let mut sib = text("Ref").key("sib").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        match mode {
            // 0: multi-level flex row `items_baseline`.
            0 => row().size(400.0, 140.0).items_baseline().gap(8.0).child(wrap).child(sib),
            // 1: multi-level CSS Grid `items_baseline`.
            1 => el().size(400.0, 140.0).equal_columns(2).items_baseline().gap(8.0).child(wrap).child(sib),
            // 2: multi-level ancestor `self_baseline` inside `items_start` row.
            2 => {
                wrap = wrap.self_baseline();
                sib = sib.self_baseline();
                row().size(400.0, 140.0).items_start().gap(8.0).child(wrap).child(sib)
            }
            // 3: `safe baseline` safety modifier must still match `AlignItemsKeyword::Baseline`.
            3 => {
                let mut root = row().size(400.0, 140.0).gap(8.0).child(wrap).child(sib);
                root.style.set_align_items(AlignItems::safe(AlignItemsKeyword::Baseline));
                root
            }
            // 4: `Contain::LAYOUT` suppresses exported baseline so `slot` remains independent.
            4 => row().size(400.0, 140.0).items_baseline().gap(8.0).child(wrap).child(sib),
            // 5: CSS Grid `justify_items: baseline`.
            _ => {
                let mut root = el().size(400.0, 140.0).equal_columns(2).gap(8.0).child(wrap).child(sib);
                root.style.set_justify_items(JustifyItems::BASELINE);
                root
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next = "First line wrapping onto a second line and a third line inside the centered box";
    for mode in 0u8..=5 {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (400.0, 140.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let slot_idx = node_index_of(&rt, "slot");
        let subroot = probe_reflow_subroot(&rt, "lbl");
        if mode == 4 && rt.core().commit.layout.supports_subtree_layout() {
            assert_eq!(subroot, Some(slot_idx), "contain:layout must keep slot independent");
        } else {
            assert_eq!(subroot, None, "baseline mode {mode} must fall back to full layout");
        }

        let sib0 = rect_of(&rt, "sib");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (400.0, 140.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        let sib1 = rect_of(&rt, "sib");
        if mode <= 3 {
            assert!((sib1[1] - sib0[1]).abs() > 5.0, "baseline mode {mode} sibling must shift: {sib0:?} -> {sib1:?}");
        }
        for key in ["wrap", "slot", "lbl", "sib"] {
            assert_rect_eq(rect_of(&rt, key), rect_of(&ref_rt, key), &format!("baseline mode {mode} {key}"));
        }
    }
}

#[test]
fn position_and_display_block_subroot_boundaries_match_full_layout() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        match mode {
            // 0: Position::Static subroot must not capture an absolute descendant at (0, 0).
            0 => {
                let mut slot = row()
                    .key("slot")
                    .size(200.0, 100.0)
                    .child(lbl)
                    .child(el().key("probe").size(20.0, 20.0).pin(Some(0.0), Some(0.0), None, None));
                slot.style.set_position(Position::Static);
                col().size(500.0, 200.0).pl(80.0).pt(40.0).child(slot)
            }
            // 1: Position::Fixed subroot; 2: Position::Sticky subroot.
            1 | 2 => {
                let mut slot = row().key("slot").size(200.0, 100.0).child(lbl).child(el().key("probe").size(16.0, 16.0));
                slot.style.set_position(if mode == 1 { Position::Fixed } else { Position::Sticky });
                col().size(500.0, 200.0).pl(40.0).pt(20.0).child(slot)
            }
            // 3: escaping Position::Fixed descendant inside Position::Relative subroot.
            // 6: same, but `Contain::LAYOUT` establishes a fixed containing block.
            3 | 6 => {
                let mut fixed_child = el().key("probe").size(20.0, 20.0);
                fixed_child.style.modify_cold(|s| {
                    s.position = Position::Fixed;
                    s.inset.left = LengthPercentageAuto::length(0.0);
                    s.inset.top = LengthPercentageAuto::length(0.0);
                });
                let mut slot = row().key("slot").size(200.0, 100.0).child(lbl).child(fixed_child);
                if mode == 6 {
                    slot.style.set_contain(Contain::LAYOUT);
                }
                col().size(500.0, 200.0).pl(80.0).pt(40.0).child(slot)
            }
            // 4: Position::Absolute subroot with fixed size and fixed inset remains independent.
            4 => {
                let slot = row()
                    .key("slot")
                    .size(200.0, 100.0)
                    .absolute(40.0, 30.0)
                    .child(lbl)
                    .child(el().key("probe").size(16.0, 16.0));
                col().size(500.0, 200.0).child(slot)
            }
            // 5: Display::Block subroot inside Display::Block root (collapsible top margin).
            _ => {
                let mut slot = el().key("slot").size(200.0, 100.0).child(lbl.mt(20.0)).child(el().key("probe").size(16.0, 16.0));
                slot.style.set_display(Display::Block);
                let mut root = el().size(400.0, 200.0).child(slot);
                root.style.set_display(Display::Block);
                root
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next = "Much longer live status text";
    for mode in 0u8..=6 {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (500.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let slot_idx = node_index_of(&rt, "slot");
        let subroot = probe_reflow_subroot(&rt, "lbl");
        if matches!(mode, 4 | 6) && rt.core().commit.layout.supports_subtree_layout() {
            assert_eq!(subroot, Some(slot_idx), "pos/display mode {mode} must remain independent");
        } else {
            assert_eq!(subroot, None, "pos/display mode {mode} must fall back to full layout");
        }

        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (500.0, 200.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        for key in ["slot", "lbl", "probe"] {
            assert_rect_eq(rect_of(&rt, key), rect_of(&ref_rt, key), &format!("pos/display mode {mode} {key}"));
        }
    }
}

#[test]
fn mid_pass_fallback_invalidates_layout_cache_and_text_epoch() {
    // Part A: `has_auto_widgets` fallback must not leave `slot` empty under a cached `root`.
    struct AutoS {
        status: LiveText,
        edit: TextEdit,
    }
    fn build_auto(label: &str, live: Option<&LiveText>, edit: &TextEdit) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        col().size(400.0, 260.0).child(
            col()
                .key("slot")
                .size(260.0, 200.0)
                .items_start()
                .gap(4.0)
                .child(row().key("pill").px(6.0).fill(PILL_BG).child(lbl))
                .child(
                    text_input(edit, TextStyle::new(13.0, 400.0).lh(18.0))
                        .key("field")
                        .w(200.0)
                        .line_widget_auto(0, el().key("lw").size(40.0, 12.0)),
                ),
        )
    }
    let auto_status = LiveText::new("Hi");
    let edit = TextEdit::new("Hello");
    let mut auto_rt = Runtime::new(
        AutoS { status: auto_status.clone(), edit },
        |s: &AutoS, _| build_auto("Hi", Some(&s.status), &s.edit),
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    auto_rt.frame(0.0);
    if auto_rt.core().commit.layout.supports_subtree_layout() {
        assert_eq!(
            probe_reflow_subroot(&auto_rt, "lbl"),
            Some(node_index_of(&auto_rt, "slot")),
            "auto-widget case must enter try_run_reflow_subtree via slot"
        );
    }
    let auto_next = "Much wider status after fallback";
    let pill_w0 = rect_of(&auto_rt, "pill")[2];
    let commits0 = auto_rt.stats.commits;
    assert!(auto_status.set_instant(auto_next));
    auto_rt.frame(DT);
    assert_eq!(auto_rt.stats.commits, commits0);
    assert!(rect_of(&auto_rt, "pill")[2] > pill_w0 + 20.0, "auto-widget fallback must reflow pill");
    let mut auto_ref = Runtime::new(
        (auto_next.to_owned(), TextEdit::new("Hello")),
        |s: &(String, TextEdit), _| build_auto(&s.0, None, &s.1),
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    auto_ref.frame(0.0);
    assert_rect_eq(rect_of(&auto_rt, "pill"), rect_of(&auto_ref, "pill"), "auto-widget pill");

    // Parts B & C: entry epoch mismatch + mid-pass font-epoch aborts after compute and during relayout.
    struct CacheS {
        status: LiveText,
    }
    fn build_cache(label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label)
            .key("lbl")
            .w(120.0)
            .wrap()
            .font(TextStyle::new(13.0, 400.0).lh(18.0))
            .color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        col()
            .size(420.0, 240.0)
            .child(text("External").key("ext").font(TextStyle::new(13.0, 400.0)).color(INK))
            .child(
                row().key("slot").size(300.0, 120.0).gap(6.0).child(lbl).child(
                    text("Sibling paragraph wrapping inside fixed slot")
                        .key("sib")
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(TextStyle::new(13.0, 400.0).lh(18.0))
                        .color(INK),
                ),
            )
    }

    // Part B: stale `commit.text_epoch` on entry must fall back so `ext` is not stranded.
    let status_b = LiveText::new("Hi");
    let mut rt_b = Runtime::new(
        CacheS { status: status_b.clone() },
        |s: &CacheS, _| build_cache("Hi", Some(&s.status)),
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    let epoch_b0 = rt_b.core().text.text_epoch();
    rt_b.core_mut().text.invalidate_measurements();
    let lbl_b_id = find_node(&rt_b, "lbl").id;
    assert!(
        rt_b.core_mut()
            .try_reflow_subtree(&[LiveTextReflow { id: lbl_b_id, instant: true, snap_only: false }])
            .is_none(),
        "stale commit.text_epoch must bypass subtree-only reflow"
    );
    assert!(status_b.set_instant("Updated line wrapping across width"));
    rt_b.frame(DT);
    let epoch_b1 = rt_b.core().text.text_epoch();
    assert!(epoch_b1 > epoch_b0);
    assert_eq!(find_node(&rt_b, "ext").text_epoch(), epoch_b1);
    assert_eq!(find_node(&rt_b, "lbl").text_epoch(), epoch_b1);

    // Part C: mid-pass abort after `compute_layout` and before `relayout_text_node`.
    for stage in [SUBTREE_BUMP_AFTER_COMPUTE, SUBTREE_BUMP_BEFORE_RELAYOUT] {
        let mut rt = Runtime::new(
            CacheS { status: LiveText::new("Hi") },
            |s: &CacheS, _| build_cache("Hi", Some(&s.status)),
            (420.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        if !rt.core().commit.layout.supports_subtree_layout() {
            continue;
        }
        let epoch0 = rt.core().text.text_epoch();
        let root_slot = rt.core().tree.root_slot().unwrap();
        let root_taffy = rt.core().tree.node(root_slot).taffy;
        let slot_taffy = find_node(&rt, "slot").taffy;
        let lbl_idx = node_index_of(&rt, "lbl");
        let lbl_id = find_node(&rt, "lbl").id;
        let lbl_taffy = find_node(&rt, "lbl").taffy;
        let sib_taffy = find_node(&rt, "sib").taffy;
        let prev_lbl_local = rt.node_local_of(find_node(&rt, "lbl"));
        let prev_sib_local = rt.node_local_of(find_node(&rt, "sib"));
        assert!(rt.core().commit.layout.has_cached_layout(root_taffy));
        assert!(rt.core().commit.layout.has_cached_layout(slot_taffy));

        rt.core_mut().tree.node_mut(lbl_idx).set_text_layout(None);
        let _ = arm_subtree_epoch_bump(stage);
        let res = rt.core_mut().try_reflow_subtree(&[LiveTextReflow {
            id: lbl_id,
            instant: true,
            snap_only: false,
        }]);
        assert_eq!(arm_subtree_epoch_bump(0), 0, "stage {stage} hook must be consumed");
        assert!(res.is_none(), "stage {stage} must abort subtree reflow");
        let epoch1 = rt.core().text.text_epoch();
        assert_eq!(epoch1, epoch0 + 1);
        for (name, slot_id) in [("root", root_taffy), ("slot", slot_taffy), ("lbl", lbl_taffy), ("sib", sib_taffy)] {
            assert!(
                !rt.core().commit.layout.has_cached_layout(slot_id),
                "stage {stage} must clear CompactCache on {name}"
            );
        }
        assert_ne!(find_node(&rt, "lbl").text_epoch(), epoch1, "stage {stage} must invalidate lbl text_epoch");
        assert_ne!(find_node(&rt, "sib").text_epoch(), epoch1, "stage {stage} must invalidate sib text_epoch");
        assert_eq!(rt.node_local_of(find_node(&rt, "lbl")), prev_lbl_local);
        assert_eq!(rt.node_local_of(find_node(&rt, "sib")), prev_sib_local);

        // End-to-end fallback through `Runtime::frame` refreshes every text node with exact rects.
        let next = "First line wrapping onto a second line inside the narrow column";
        let status2 = LiveText::new("Hi");
        let mut rt2 = Runtime::new(
            CacheS { status: status2.clone() },
            |s: &CacheS, _| build_cache("Hi", Some(&s.status)),
            (420.0, 240.0),
            Env::new(true, 1.0),
        );
        rt2.frame(0.0);
        let c0 = rt2.stats.commits;
        let _ = arm_subtree_epoch_bump(stage);
        assert!(status2.set_instant(next));
        rt2.frame(DT);
        assert_eq!(arm_subtree_epoch_bump(0), 0, "stage {stage} e2e hook must be consumed");
        assert_eq!(rt2.stats.commits, c0);
        let e2 = rt2.core().text.text_epoch();
        for key in ["ext", "lbl", "sib"] {
            assert_eq!(find_node(&rt2, key).text_epoch(), e2, "stage {stage} e2e {key} epoch");
        }
        let mut ref_rt = Runtime::new(next.to_owned(), |s: &String, _| build_cache(s, None), (420.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        for key in ["ext", "slot", "lbl", "sib"] {
            assert_rect_eq(rect_of(&rt2, key), rect_of(&ref_rt, key), &format!("stage {stage} e2e {key}"));
        }
    }
}

#[test]
fn fixed_size_centered_wrapped_label_reflows_under_multilevel_baseline() {
    struct S { status: LiveText, grid: bool }
    const NEXT: &str = "First line wrapping onto a second line and a third line inside the centered box";
    fn build(grid: bool, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").size(120.0, 100.0).wrap().align_y(Align::Center)
            .font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
        let wrap = col().key("wrap").child(lbl);
        let sib = text("Ref").key("sib").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        (if grid { el().equal_columns(2) } else { row() })
            .size(400.0, 140.0).items_baseline().gap(8.0).child(wrap).child(sib)
    }
    for grid in [false, true] {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), grid }, |s: &S, _| build(s.grid, "Hi", Some(&s.status)), (400.0, 140.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (sib0, commits0) = (rect_of(&rt, "sib"), rt.stats.commits);
        assert!(status.set_instant(NEXT));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);
        assert!((rect_of(&rt, "sib")[1] - sib0[1]).abs() > 5.0, "grid={grid} sibling must shift");
        let mut ref_rt = Runtime::new(grid, |g: &bool, _| build(*g, NEXT, None), (400.0, 140.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        for k in ["wrap", "lbl", "sib"] { assert_rect_eq(rect_of(&rt, k), rect_of(&ref_rt, k), k); }
    }
}

#[test]
fn snap_reflow_chain_stops_at_definite_pct_padding_container() {
    struct S { status: LiveText, expanded: bool }
    const NEXT: &str = "Agent inspecting";
    fn build(label: &str, live: Option<&LiveText>, expanded: bool) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
        if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
        let fast = Spring::snappy(0.25, 0.0);
        let mut slot = row().key("slot").size(280.0, 140.0).gap(8.0)
            .child(row().key("pill").px(6.0).fill(PILL_BG).motion(fast).child(lbl))
            .child(el().key("badge").size(16.0, 16.0).fill(BADGE).motion(fast));
        let p = LengthPercentage::percent(0.1);
        slot.style.modify_cold(|s| s.padding = Rect { left: p, right: p, top: p, bottom: p });
        let other = el().key("other").w(if expanded { 220.0 } else { 80.0 }).h(40.0).fill(BADGE).motion(Spring::new(0.6, 0.0));
        col().size(500.0, 200.0).child(slot).child(other)
    }
    let status = LiveText::new("Hi");
    let mut rt = Runtime::new(S { status: status.clone(), expanded: false }, |s: &S, _| build("Hi", Some(&s.status), s.expanded), (500.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert_eq!(probe_reflow_subroot(&rt, "lbl"), None);
    rt.update(|s, tx| { s.expanded = true; tx.animated(); });
    assert!(rt.frame(DT));
    let (other_id, badge_id) = (find_node(&rt, "other").id, find_node(&rt, "badge").id);
    let moving = |r: &Runtime<S>, id| r.core().scene.store().is_animating(id, rune_motion::prop::FRAME);
    assert!(moving(&rt, other_id));
    let commits0 = rt.stats.commits;
    assert!(status.set_instant(NEXT) && rt.frame(DT) && rt.stats.commits == commits0);
    assert!(moving(&rt, other_id) && !moving(&rt, badge_id));
    let mut ref_rt = Runtime::new((), |_: &(), _| build(NEXT, None, true), (500.0, 200.0), Env::new(true, 1.0));
    ref_rt.frame(0.0);
    for k in ["slot", "pill", "badge"] { assert_rect_eq(rect_of(&rt, k), rect_of(&ref_rt, k), k); }
    assert!(status.set("Hi") && rt.frame(DT) && moving(&rt, badge_id));
    assert!(status.set_instant("Hi") && rt.frame(DT) && moving(&rt, other_id) && !moving(&rt, badge_id));
}
